import type { KnowledgeEdge, KnowledgeNode } from '../types';

export type FormationMode = 'brain' | 'planet' | 'body' | 'blackhole' | 'galaxy';
export type ColorByMode = 'area' | 'agent' | 'type' | 'age' | 'mono';

export interface Vec3 {
  x: number;
  y: number;
  z: number;
}

export interface AmbientParticle {
  id: number;
  cluster: number;
  category: string;
  kind: 'memory' | 'note' | 'hub' | 'tag' | 'concept';
  seed: number;
  ageNorm: number; // 0 = oldest, 1 = newest
  weight: number;  // size multiplier
  alpha: number;
  phase: number;
  layer: 'core' | 'ring' | 'lens' | 'frontBand';
  targets: Record<FormationMode, Vec3>;
}

export interface DustParticle {
  x: number;
  y: number;
  z: number;
  size: number;
  alpha: number;
  speed: number;
  phase: number;
}

export interface FormationScene {
  nodeTargets: Record<FormationMode, Record<string, Vec3>>;
  hubTargets: Record<FormationMode, Record<string, Vec3>>;
  ambient: AmbientParticle[];
  dust: DustParticle[];
  /** Indices into ambient array paired for delicate cortical filaments */
  filamentPairs: Array<[number, number]>;
}

export const MONO_SWATCHES = [
  { id: 'white', label: 'White', hex: '#f8fafc', rgb: [248, 250, 252] as [number, number, number] },
  { id: 'cyan', label: 'Cyan', hex: '#5eead4', rgb: [94, 234, 212] as [number, number, number] },
  { id: 'mint', label: 'Mint', hex: '#4ade80', rgb: [74, 222, 128] as [number, number, number] },
  { id: 'violet', label: 'Violet', hex: '#c084fc', rgb: [192, 132, 252] as [number, number, number] },
  { id: 'rose', label: 'Rose', hex: '#f472b6', rgb: [244, 114, 182] as [number, number, number] },
] as const;

export const AREA_PALETTE: Array<[number, number, number]> = [
  [74, 222, 128],   // vivid emerald green
  [56, 189, 248],   // electric sky blue
  [129, 140, 248],  // luminous indigo
  [244, 114, 182],  // rose pink
  [45, 212, 191],   // bright teal
  [192, 132, 252],  // soft orchid violet
  [251, 146, 60],   // warm coral orange
  [250, 204, 21],   // sunlit amber
  [96, 165, 250],   // azure
  [232, 121, 249],  // magenta lilac
  [52, 211, 153],   // jade mint
  [248, 113, 113],  // crimson coral
];

export const AGENT_PALETTE: Record<string, [number, number, number]> = {
  hub: [56, 189, 248],
  note: [250, 204, 21],
  workflow_rule: [192, 132, 252],
  user_profile: [74, 222, 128],
  preference: [251, 146, 60],
  fact: [96, 165, 250],
  tag: [45, 212, 191],
  concept: [244, 114, 182],
};

export const TYPE_PALETTE: Record<string, [number, number, number]> = {
  hub: [56, 189, 248],
  memory: [129, 140, 248],
  note: [250, 204, 21],
  tag: [45, 212, 191],
  concept: [244, 114, 182],
};

export type GlyphKind =
  | 'arch'
  | 'diamond'
  | 'dot'
  | 'triangle'
  | 'squarePlus'
  | 'crosshair'
  | 'hex'
  | 'minus'
  | 'bars'
  | 'chevron';

export const HUB_GLYPHS: GlyphKind[] = [
  'arch',
  'diamond',
  'dot',
  'triangle',
  'squarePlus',
  'crosshair',
  'hex',
  'minus',
  'bars',
  'chevron',
];

export function hashString(str: string): number {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < str.length; i++) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 16777619) >>> 0;
  }
  return h >>> 0;
}

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function clamp(v: number, lo: number, hi: number): number {
  return v < lo ? lo : v > hi ? hi : v;
}

/**
 * Pronounced cortical gyri/sulci ridges so the brain's iconic folded silhouette shines.
 */
function corticalFold(theta: number, phi: number, side: number): number {
  const s1 = Math.sin(theta * 5.8 + Math.cos(phi * 4.6) * 1.9 + side * 0.45);
  const s2 = Math.cos(phi * 8.2 - Math.sin(theta * 6.8) * 1.5 - side * 0.85);
  const s3 = Math.sin((theta * 11.0 + phi * 7.2) * 0.85 + side * 1.15);
  return 0.89 + 0.08 * s1 + 0.055 * s2 + 0.03 * s3;
}

/**
 * Heroic anatomically-proportioned twin-hemisphere 3D human brain.
 * Axes: X = left/right hemispheres, Y = top/bottom (-Y is up), Z = anterior(+)/posterior(-).
 */
function sampleBrainPoint(
  rng: () => number,
  regionIndex: number,
  regionCount: number,
  isNode = false
): Vec3 {
  // Cerebellum tucked neatly underneath posterior occipital lobes (ambient only for clean real graph)
  if (!isNode && rng() < 0.13) {
    const side = rng() < 0.5 ? -1 : 1;
    const u = rng() * Math.PI * 2;
    const v = Math.acos(clamp(rng() * 2 - 1, -1, 1));
    const shell = 0.8 + rng() * 0.22;
    const folia = 1 + 0.07 * Math.sin(v * 22);
    return {
      x: side * 48 + Math.sin(v) * Math.cos(u) * 44 * shell * folia,
      y: 94 + Math.cos(v) * 40 * shell,
      z: -102 + Math.sin(v) * Math.sin(u) * 56 * shell,
    };
  }

  // Subtle short brain stem hint
  if (!isNode && rng() < 0.025) {
    const t = rng();
    const ang = rng() * Math.PI * 2;
    const rad = 14 + (1 - t) * 8;
    return {
      x: Math.cos(ang) * rad,
      y: 92 + t * 54,
      z: -36 - t * 20 + Math.sin(ang) * rad * 0.85,
    };
  }

  // Map regionIndex evenly across BOTH left/right hemispheres AND full front-to-back lobes (uz in [-1, 1])!
  const side = regionCount <= 1 ? (rng() < 0.5 ? -1 : 1) : regionIndex % 2 === 0 ? -1 : 1;
  const bandFrac = (Math.floor(regionIndex / 2) + 0.5) / Math.max(1, Math.ceil(regionCount / 2));

  // Ambient spans full hemisphere evenly; real nodes distribute across ALL 360° of phi (front AND back!)
  const fullCover = !isNode && rng() < 0.58;
  const targetPhi = fullCover
    ? (rng() - 0.5) * Math.PI * 2
    : Math.PI * (bandFrac * 1.85 - 0.925);
  const targetTheta = fullCover
    ? Math.acos(clamp(rng() * 1.86 - 0.86, -1, 1))
    : 0.62 + ((regionIndex * 0.6180339) % 1) * 1.48;

  // For real nodes, bias z evenly from -1 (occipital) to +1 (frontal) instead of cos(phi) > 0
  const spread = fullCover ? 0 : isNode ? 0.52 : 0.72;
  const theta = fullCover ? targetTheta : clamp(targetTheta + (rng() - 0.5) * 1.15 * spread, 0.16, Math.PI - 0.22);
  const phi = fullCover ? targetPhi : targetPhi + (rng() - 0.5) * 1.4 * spread;

  // Classic plump human cerebrum proportions (larger & bolder than before!)
  const baseX = 114;
  const baseY = 132;
  const baseZ = 192;

  const sinT = Math.sin(theta);
  let ux: number;
  const uy = -Math.cos(theta);
  let uz: number;
  if (isNode) {
    // Full anterior-posterior coverage: map bandFrac linearly across [-0.9, +0.9]
    const zBase = (bandFrac * 2 - 1) * 0.86 + (rng() - 0.5) * 0.34;
    uz = clamp(zBase, -0.96, 0.96);
    const rem = Math.sqrt(Math.max(0.04, sinT * sinT));
    ux = Math.max(0.18, Math.sqrt(Math.max(0.02, 1 - uz * uz)) * (0.45 + 0.55 * rem));
  } else {
    ux = Math.abs(sinT * Math.sin(phi));
    uz = sinT * Math.cos(phi);
  }

  // Subtle flat medial longitudinal fissure wall
  const medial = ux < 0.16 ? ux * 0.52 : ux;

  // Surface-hugging shell so folds read crystal clear from every angle
  const fold = corticalFold(theta, phi, side);
  const shell = isNode
    ? 0.8 + Math.pow(rng(), 0.45) * 0.22
    : 0.84 + Math.pow(rng(), 0.28) * 0.18;

  let x = side * (11 + medial * baseX * fold * shell);
  let y = uy * baseY * fold * shell - 14;
  let z = uz * baseZ * fold * shell;

  // Sculpt prominent temporal lobe flare on the lateral lower sides
  if (y > 4 && y < 96 && z > -76 && z < 84) {
    const tFactor = Math.exp(-Math.pow((z - 12) / 60, 2)) * Math.exp(-Math.pow((y - 46) / 38, 2));
    x += side * tFactor * 28;
    y += tFactor * 16;
  }

  // Round frontal pole & gently tuck occipital pole for iconic lateral brain curve
  if (z > 65) {
    const f = clamp((z - 65) / 130, 0, 1);
    y += f * f * 20;
    x *= 1 - f * 0.22;
  } else if (z < -60) {
    const b = clamp((-z - 60) / 135, 0, 1);
    y += b * b * 14;
    x *= 1 - b * 0.18;
  }

  // Flatten inferior base gently above cerebellum
  if (y > 76 && z > -42) {
    y = 76 + (y - 76) * 0.32;
  }

  return { x, y, z };
}

/**
 * Crisp Saturn-like planet: tight luminous sphere + distinct tilted dual rings with Cassini gap!
 */
function samplePlanetPoint(
  rng: () => number,
  regionIndex: number,
  regionCount: number,
  isNode = false
): { vec: Vec3; layer: 'core' | 'ring' } {
  const isRing = !isNode && rng() < 0.34;
  if (isRing) {
    const angle = rng() * Math.PI * 2;
    // Two concentric rings with clear dark Cassini gap between 236 and 252
    const band = rng() < 0.66 ? 196 + rng() * 40 : 254 + rng() * 32;
    const rx = Math.cos(angle) * band;
    const rz = Math.sin(angle) * band;
    const ry = (rng() - 0.5) * 3.0;
    const tiltX = 0.36;
    const tiltZ = -0.26;
    const y1 = ry * Math.cos(tiltX) - rz * Math.sin(tiltX);
    const z1 = ry * Math.sin(tiltX) + rz * Math.cos(tiltX);
    return {
      vec: {
        x: rx * Math.cos(tiltZ) - y1 * Math.sin(tiltZ),
        y: rx * Math.sin(tiltZ) + y1 * Math.cos(tiltZ),
        z: z1,
      },
      layer: 'ring',
    };
  }

  // Even Fibonacci patches across a tight crisp sphere
  const golden = 2.399963229728653;
  const idxNorm = (regionIndex + 0.5) / Math.max(1, regionCount);
  const centerY = 1 - 2 * clamp(idxNorm * 0.84 + 0.08, 0.06, 0.94);
  const centerPhi = regionIndex * golden;

  const fullCover = !isNode && rng() < 0.62;
  const yNorm = fullCover
    ? clamp(rng() * 2 - 1, -0.99, 0.99)
    : clamp(centerY + (rng() - 0.5) * 0.95, -0.98, 0.98);
  const lat = Math.asin(yNorm);
  const lon = fullCover
    ? rng() * Math.PI * 2
    : centerPhi + (rng() - 0.5) * 1.9;
  const r = 136 + (rng() - 0.5) * (isNode ? 8 : 6);
  return {
    vec: {
      x: Math.cos(lat) * Math.cos(lon) * r,
      y: Math.sin(lat) * r,
      z: Math.cos(lat) * Math.sin(lon) * r,
    },
    layer: 'core',
  };
}

/**
 * Unmistakable heroic 3D luminous human body silhouette (broad shoulders, clear head,
 * outstretched relaxed arms, central bright spine, separated legs).
 */
function sampleBodyPoint(rng: () => number, regionIndex: number, regionCount: number): Vec3 {
  const u = regionCount > 1 && rng() < 0.35
    ? ((regionIndex + rng()) / regionCount)
    : rng();
  const mirror = rng() < 0.5 ? -1 : 1;

  // Head
  if (u < 0.14) {
    const a = rng() * Math.PI * 2;
    const v = Math.acos(clamp(rng() * 2 - 1, -1, 1));
    const r = 34 * (0.86 + rng() * 0.16);
    return {
      x: Math.sin(v) * Math.cos(a) * r * 0.82,
      y: -182 + Math.cos(v) * r * 1.06,
      z: Math.sin(v) * Math.sin(a) * r * 0.88,
    };
  }
  // Neck + luminous spinal column axis
  if (u < 0.21) {
    const t = rng();
    const ang = rng() * Math.PI * 2;
    const rad = t < 0.2 ? 12 : 6.5;
    return {
      x: Math.cos(ang) * rad,
      y: -144 + t * 156,
      z: Math.sin(ang) * rad * 0.85,
    };
  }
  // Sculpted torso (broad upper chest, tapered waist, flared pelvis)
  if (u < 0.48) {
    const t = rng();
    const ang = rng() * Math.PI * 2;
    const w = t < 0.28
      ? 62 - t * 28
      : t < 0.68
      ? 52 - (t - 0.28) * 32
      : 40 + (t - 0.68) * 44;
    const d = 26 - Math.abs(t - 0.28) * 8;
    const shell = 0.78 + rng() * 0.24;
    return {
      x: Math.cos(ang) * w * shell,
      y: -124 + t * 144,
      z: Math.sin(ang) * d * shell,
    };
  }
  // Outstretched relaxed arms clearly separated from torso
  if (u < 0.72) {
    const t = rng();
    const sx = mirror * (62 + t * 88);
    const sy = -114 + t * 96 + Math.sin(t * 2.2) * 10;
    const sz = Math.sin(t * 1.7) * 16;
    const ang = rng() * Math.PI * 2;
    const rad = (13 - t * 5) * (0.65 + rng() * 0.4);
    return {
      x: sx + Math.cos(ang) * rad * 0.8,
      y: sy + Math.sin(ang) * rad,
      z: sz + Math.sin(ang) * rad * 0.7,
    };
  }
  // Clearly separated strong legs
  const t = rng();
  const lx = mirror * (28 + t * 26);
  const ly = 20 + t * 186;
  const ang = rng() * Math.PI * 2;
  const rad = (20 - t * 9) * (0.68 + rng() * 0.36);
  return {
    x: lx + Math.cos(ang) * rad,
    y: ly,
    z: Math.sin(ang) * rad * 0.92 + (t > 0.94 ? 10 : 0),
  };
}

/**
 * Interstellar Gargantua-style black hole:
 * pure dark central void + razor-bright photon ring + wide sweeping horizontal accretion disk
 * + crisp upper/lower lensed halo arcs!
 */
function sampleBlackHolePoint(
  rng: () => number,
  regionIndex: number,
  regionCount: number,
  isNode = false
): { vec: Vec3; layer: 'core' | 'ring' | 'lens' | 'frontBand' } {
  const modeRoll = rng();
  const baseAngle = ((regionIndex + 0.5) / Math.max(1, regionCount)) * Math.PI * 2;

  const tiltX = 0.2;
  const tiltZ = -0.14;
  const applyTilt = (x: number, y: number, z: number): Vec3 => {
    const y1 = y * Math.cos(tiltX) - z * Math.sin(tiltX);
    const z1 = y * Math.sin(tiltX) + z * Math.cos(tiltX);
    return {
      x: x * Math.cos(tiltZ) - y1 * Math.sin(tiltZ),
      y: x * Math.sin(tiltZ) + y1 * Math.cos(tiltZ),
      z: z1,
    };
  };

  // Razor-bright photon ring hugging event horizon (r = 74..82)
  if (!isNode && modeRoll < 0.22) {
    const a = rng() * Math.PI * 2;
    const r = 74 + Math.pow(rng(), 1.6) * 10;
    return {
      vec: {
        x: Math.cos(a) * r,
        y: Math.sin(a) * r,
        z: 0,
      },
      layer: 'lens',
    };
  }

  // Gravitationally lensed outer halo arc curving around top/bottom of the void (strictly outside r=75!)
  if (!isNode && modeRoll < 0.34) {
    const a = rng() * Math.PI;
    const upper = rng() < 0.5 ? -1 : 1;
    const r = 78 + Math.pow(rng(), 1.4) * 38;
    return {
      vec: {
        x: Math.cos(a) * r * 1.04,
        y: upper * Math.sin(a) * r * 0.96,
        z: -24 - rng() * 14,
      },
      layer: 'lens',
    };
  }

  // Wide sweeping accretion disk outside the event horizon
  const dist = isNode
    ? 104 + Math.pow(rng(), 0.72) * 150
    : 82 + Math.pow(rng(), 1.25) * 196;
  const swirl = Math.log(dist / 64) * 1.6;
  const angle = isNode
    ? baseAngle + swirl + (rng() - 0.5) * 1.25
    : rng() * Math.PI * 2 + swirl * 0.35;
  const thickness = isNode ? 10 : (1 - clamp((dist - 82) / 196, 0, 1)) * 10 + 2.5;
  const y = (rng() - 0.5) * thickness * 2;

  return {
    vec: applyTilt(Math.cos(angle) * dist, y, Math.sin(angle) * dist),
    layer: 'ring',
  };
}

/**
 * Grand-design 4-arm logarithmic spiral galaxy with luminous bulge core.
 */
function sampleGalaxyPoint(
  rng: () => number,
  regionIndex: number,
  regionCount: number,
  isNode = false
): Vec3 {
  const arms = 4;
  const armIdx = isNode ? regionIndex % arms : Math.floor(rng() * arms);
  const baseArmAngle = (armIdx / arms) * Math.PI * 2;

  // Bright dense galactic core bulge
  if (!isNode && rng() < 0.18) {
    const u = rng() * Math.PI * 2;
    const v = Math.acos(clamp(rng() * 2 - 1, -1, 1));
    const r = Math.pow(rng(), 1.7) * 58;
    return {
      x: Math.sin(v) * Math.cos(u) * r * 1.15,
      y: Math.cos(v) * r * 0.36,
      z: Math.sin(v) * Math.sin(u) * r * 1.15,
    };
  }

  const rFrac = isNode
    ? 0.2 + Math.pow(rng(), 0.78) * 0.8
    : Math.pow(rng(), 0.82);
  const r = 22 + rFrac * 245;
  const twist = rFrac * 5.2;
  const spread = (rng() - 0.5) * (0.16 + rFrac * 0.26) + (rng() - 0.5) * 0.08;
  const regionJitter = isNode
    ? ((regionIndex / Math.max(1, regionCount)) - 0.5) * 0.28
    : 0;
  const angle = baseArmAngle + twist + spread + regionJitter;
  const thickness = (1 - rFrac * 0.82) * 14 + 2;

  return {
    x: Math.cos(angle) * r,
    y: (rng() - 0.5) * thickness,
    z: Math.sin(angle) * r,
  };
}

function parseAgeMs(iso?: string | null): number | null {
  if (!iso) return null;
  const t = Date.parse(iso);
  return Number.isFinite(t) ? t : null;
}

export function buildFormationScene(
  nodes: KnowledgeNode[],
  edges: KnowledgeEdge[],
  simpleMode: boolean
): FormationScene {
  const formations: FormationMode[] = ['brain', 'planet', 'body', 'blackhole', 'galaxy'];

  const clusterIds = Array.from(new Set(nodes.map((n) => n.cluster))).sort((a, b) => a - b);
  const clusterIndex = new Map<number, number>();
  clusterIds.forEach((cid, i) => clusterIndex.set(cid, i));
  const regionCount = Math.max(1, clusterIds.length);

  let minTs = Infinity;
  let maxTs = -Infinity;
  for (const n of nodes) {
    const t = parseAgeMs(n.updated_at);
    if (t !== null) {
      if (t < minTs) minTs = t;
      if (t > maxTs) maxTs = t;
    }
  }
  const hasRange = Number.isFinite(minTs) && Number.isFinite(maxTs) && maxTs > minTs;

  const nodeTargets: Record<FormationMode, Record<string, Vec3>> = {
    brain: {},
    planet: {},
    body: {},
    blackhole: {},
    galaxy: {},
  };

  for (const node of nodes) {
    const seed = hashString(node.id);
    const rng = mulberry32(seed);
    const rIdx = clusterIndex.get(node.cluster) ?? 0;

    nodeTargets.brain[node.id] = sampleBrainPoint(rng, rIdx, regionCount, true);
    nodeTargets.planet[node.id] = samplePlanetPoint(rng, rIdx, regionCount, true).vec;
    nodeTargets.body[node.id] = sampleBodyPoint(rng, rIdx, regionCount);
    nodeTargets.blackhole[node.id] = sampleBlackHolePoint(rng, rIdx, regionCount, true).vec;
    nodeTargets.galaxy[node.id] = sampleGalaxyPoint(rng, rIdx, regionCount, true);
  }

  const hubTargets: Record<FormationMode, Record<string, Vec3>> = {
    brain: {},
    planet: {},
    body: {},
    blackhole: {},
    galaxy: {},
  };

  const hubs = nodes.filter((n) => n.kind === 'hub');
  for (const mode of formations) {
    for (const hub of hubs) {
      const members = nodes.filter((n) => n.cluster === hub.cluster && n.id !== hub.id);
      if (members.length === 0) {
        hubTargets[mode][hub.id] = { ...nodeTargets[mode][hub.id] };
        continue;
      }
      let sx = 0;
      let sy = 0;
      let sz = 0;
      for (const m of members) {
        const p = nodeTargets[mode][m.id];
        sx += p.x;
        sy += p.y;
        sz += p.z;
      }
      const cx = sx / members.length;
      const cy = sy / members.length;
      const cz = sz / members.length;
      const base = nodeTargets[mode][hub.id];
      const blended = {
        x: cx * 0.56 + base.x * 0.44,
        y: cy * 0.56 + base.y * 0.44,
        z: cz * 0.56 + base.z * 0.44,
      };
      if (mode === 'brain') {
        blended.x *= 1.08;
        blended.y *= 1.06;
        blended.z *= 1.08;
      } else if (mode === 'planet') {
        const len = Math.hypot(blended.x, blended.y, blended.z) || 1;
        const scale = 140 / len;
        blended.x *= scale;
        blended.y *= scale;
        blended.z *= scale;
      } else if (mode === 'blackhole') {
        const r = Math.hypot(blended.x, blended.z) || 1;
        if (r < 118) {
          blended.x = (blended.x / r) * 124;
          blended.z = (blended.z / r) * 124;
        }
      }
      hubTargets[mode][hub.id] = blended;
      nodeTargets[mode][hub.id] = blended;
    }
  }

  // Lush volumetric particle cloud (2,100 in full mode, 480 in simple mode)
  const ambientCount = simpleMode ? 480 : 2100;
  const ambient: AmbientParticle[] = [];
  const baseRng = mulberry32(hashString(`ambient:${nodes.length}:${edges.length}:${regionCount}`));
  const sampleCategories = ['fact', 'workflow_rule', 'note', 'user_profile', 'tag', 'concept'];

  for (let i = 0; i < ambientCount; i++) {
    const rIdx = i % regionCount;
    const cluster = clusterIds[rIdx] ?? 0;
    const pRng = mulberry32(0x9e3779b9 ^ Math.imul(i + 1, 2654435761));

    const anchor = nodes.length > 0 && pRng() < 0.28
      ? nodes[Math.floor(pRng() * nodes.length)]
      : null;

    const jitter = () => (pRng() - 0.5) * 32;
    const brainP = anchor && pRng() < 0.52
      ? {
          x: nodeTargets.brain[anchor.id].x + jitter(),
          y: nodeTargets.brain[anchor.id].y + jitter(),
          z: nodeTargets.brain[anchor.id].z + jitter(),
        }
      : sampleBrainPoint(pRng, rIdx, regionCount, false);

    const bhSample = sampleBlackHolePoint(pRng, rIdx, regionCount, false);
    const planetSample = samplePlanetPoint(pRng, rIdx, regionCount, false);

    const targets: Record<FormationMode, Vec3> = {
      brain: brainP,
      planet: planetSample.vec,
      body: sampleBodyPoint(pRng, rIdx, regionCount),
      blackhole: bhSample.vec,
      galaxy: sampleGalaxyPoint(pRng, rIdx, regionCount, false),
    };

    const cat = anchor
      ? anchor.category
      : sampleCategories[Math.floor(pRng() * sampleCategories.length)];
    const kind = anchor
      ? anchor.kind
      : (cat === 'note' ? 'note' : cat === 'tag' ? 'tag' : cat === 'concept' ? 'concept' : 'memory');

    const anchorTs = anchor ? parseAgeMs(anchor.updated_at) : null;
    const ageNorm = anchorTs !== null && hasRange
      ? clamp((anchorTs - minTs) / (maxTs - minTs), 0, 1)
      : pRng();

    ambient.push({
      id: i,
      cluster: anchor ? anchor.cluster : cluster,
      category: cat,
      kind,
      seed: baseRng(),
      ageNorm,
      weight: 0.36 + Math.pow(pRng(), 2.8) * 1.35,
      alpha: 0.24 + Math.pow(pRng(), 1.25) * 0.72,
      phase: pRng() * Math.PI * 2,
      layer: bhSample.layer,
      targets,
    });
  }

  // Delicate neural filaments across cortical surface
  const filamentPairs: Array<[number, number]> = [];
  const step = simpleMode ? 16 : 6;
  for (let i = 0; i < ambient.length; i += step) {
    const a = ambient[i].targets.brain;
    let bestJ = -1;
    let bestD = 36 * 36;
    for (let j = i + 1; j < Math.min(ambient.length, i + 48); j++) {
      const b = ambient[j].targets.brain;
      const dx = a.x - b.x;
      const dy = a.y - b.y;
      const dz = a.z - b.z;
      const d = dx * dx + dy * dy + dz * dz;
      if (d > 64 && d < bestD) {
        bestD = d;
        bestJ = j;
      }
    }
    if (bestJ >= 0) filamentPairs.push([i, bestJ]);
  }

  // Subtle pinpoint outer starfield dust specks
  const dustCount = simpleMode ? 80 : 240;
  const dust: DustParticle[] = [];
  const dustRng = mulberry32(0x1337c0de);
  for (let i = 0; i < dustCount; i++) {
    const u = dustRng() * Math.PI * 2;
    const v = Math.acos(clamp(dustRng() * 2 - 1, -1, 1));
    const r = 210 + dustRng() * 380;
    dust.push({
      x: Math.sin(v) * Math.cos(u) * r,
      y: Math.cos(v) * r * 0.85,
      z: Math.sin(v) * Math.sin(u) * r,
      size: 0.55 + dustRng() * 0.85,
      alpha: 0.14 + dustRng() * 0.34,
      speed: 0.1 + dustRng() * 0.22,
      phase: dustRng() * Math.PI * 2,
    });
  }

  return { nodeTargets, hubTargets, ambient, dust, filamentPairs };
}

export function resolveParticleColor(
  colorBy: ColorByMode,
  monoRgb: [number, number, number],
  cluster: number,
  category: string,
  kind: string,
  ageNorm: number
): [number, number, number] {
  if (colorBy === 'mono') return monoRgb;
  if (colorBy === 'type') return TYPE_PALETTE[kind] || [96, 165, 250];
  if (colorBy === 'agent') return AGENT_PALETTE[category] || [96, 165, 250];
  if (colorBy === 'age') {
    const t = clamp(ageNorm, 0, 1);
    if (t < 0.33) {
      const k = t / 0.33;
      return [
        Math.round(79 + k * (56 - 79)),
        Math.round(70 + k * (189 - 70)),
        Math.round(229 + k * (248 - 229)),
      ];
    }
    if (t < 0.66) {
      const k = (t - 0.33) / 0.33;
      return [
        Math.round(56 + k * (74 - 56)),
        Math.round(189 + k * (222 - 189)),
        Math.round(248 + k * (128 - 248)),
      ];
    }
    const k = (t - 0.66) / 0.34;
    return [
      Math.round(74 + k * (244 - 74)),
      Math.round(222 + k * (114 - 222)),
      Math.round(128 + k * (182 - 128)),
    ];
  }
  return AREA_PALETTE[Math.abs(cluster) % AREA_PALETTE.length];
}

export function rgbToCss(rgb: [number, number, number], alpha = 1): string {
  return `rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, ${alpha})`;
}
