import React, { useEffect, useMemo, useRef, useState } from 'react';
import type {
  KnowledgeEdge,
  KnowledgeGraphResponse,
  KnowledgeNode,
  MemoryFact,
  NoteEntry,
} from '../types';
import {
  NeuronGraph,
  type HoverEdgeInfo,
  type HoverNodeInfo,
  type NeuronGraphSettings,
} from './NeuronGraph';
import {
  MONO_SWATCHES,
  resolveParticleColor,
  rgbToCss,
  type ColorByMode,
  type FormationMode,
} from './brainLayouts';
import { MarkdownContent } from './MarkdownContent';
import {
  PanelLeft,
  Maximize2,
  Minimize2,
  X,
  RefreshCw,
  ArrowUpRight,
  GitBranch,
  Play,
  Square,
  List,
  Camera,
} from 'lucide-react';

interface MemoryNotesViewProps {
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
  onSearchMemories: (q: string) => Promise<MemoryFact[]>;
  onSearchNotes: (q: string) => Promise<NoteEntry[]>;
  onGetNote: (noteId: string) => Promise<NoteEntry>;
  onGetKnowledgeGraph: (q?: string) => Promise<KnowledgeGraphResponse>;
}

type LevelFilter = 'all' | 'hubs_notes' | 'core';

const DEFAULT_SETTINGS: NeuronGraphSettings = {
  colorBy: 'area',
  monoRgb: [244, 114, 182], // rose default swatch when switching to One colour
  showLinks: true,
  showNames: false, // STRICT: texts only pop up on hover/select unless user toggles Names ON
  showSymbols: true,
  motion: 1.0,
  dotSize: 1.15,
  glow: 1.5,
  dust: true,
  simpleView: false,
  privateMode: false,
};

const FORMATIONS: Array<{ id: FormationMode; label: string }> = [
  { id: 'brain', label: 'brain' },
  { id: 'planet', label: 'planet' },
  { id: 'body', label: 'body' },
  { id: 'blackhole', label: 'black hole' },
  { id: 'galaxy', label: 'galaxy' },
];

const COLOR_MODES: Array<{ id: ColorByMode; label: string }> = [
  { id: 'area', label: 'Area' },
  { id: 'agent', label: 'Agent' },
  { id: 'type', label: 'Type' },
  { id: 'age', label: 'Age' },
  { id: 'mono', label: 'One colour' },
];

function formatKindLabel(node: KnowledgeNode): string {
  switch (node.category) {
    case 'workflow_rule':
      return 'workflow';
    case 'user_profile':
      return 'profile';
    case 'preference':
      return 'preference';
    case 'note':
      return 'note';
    case 'hub':
      return 'hub';
    case 'tag':
      return 'tag';
    case 'concept':
      return 'concept';
    default:
      return node.kind === 'memory' ? 'memory' : node.category;
  }
}

function formatCategoryTitle(cat?: string): string {
  switch (cat) {
    case 'workflow_rule':
      return 'Workflow rule';
    case 'user_profile':
      return 'Profile';
    case 'preference':
      return 'Preference';
    case 'note':
      return 'Note';
    case 'hub':
      return 'Topic hub';
    case 'tag':
      return 'Tag';
    case 'concept':
      return 'Concept';
    default:
      return 'Memory';
  }
}

function formatShortDate(iso?: string | null): string {
  if (!iso) return '—';
  const dt = new Date(iso);
  if (Number.isNaN(dt.getTime())) return '—';
  return dt.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
}

function memoryPrimaryText(m: MemoryFact): string {
  if (m.object && m.object.trim().length > 0) return m.object.trim();
  const raw = (m.text || '').trim();
  if (m.subject && raw.startsWith(m.subject)) {
    const rest = raw.slice(m.subject.length).trim();
    if (m.predicate && rest.startsWith(m.predicate)) {
      return rest.slice(m.predicate.length).trim() || raw;
    }
    return rest || raw;
  }
  return raw;
}

function maskText(text: string, privateMode: boolean): string {
  if (!privateMode) return text;
  if (!text) return '';
  return '••••••••••';
}

function loadSettings(): NeuronGraphSettings {
  try {
    const raw = localStorage.getItem('luna.mindSettings.v1');
    if (!raw) return DEFAULT_SETTINGS;
    return { ...DEFAULT_SETTINGS, ...JSON.parse(raw) };
  } catch {
    return DEFAULT_SETTINGS;
  }
}

function loadFormation(): FormationMode {
  try {
    const v = localStorage.getItem('luna.mindFormation.v1');
    if (v === 'brain' || v === 'planet' || v === 'body' || v === 'blackhole' || v === 'galaxy') {
      return v;
    }
  } catch {
    // ignore
  }
  return 'brain';
}

export const MemoryNotesView: React.FC<MemoryNotesViewProps> = ({
  sidebarOpen,
  onToggleSidebar,
  onSearchMemories,
  onSearchNotes,
  onGetNote,
  onGetKnowledgeGraph,
}) => {
  const [graph, setGraph] = useState<KnowledgeGraphResponse>({
    nodes: [],
    edges: [],
    clusters: [],
    stats: {
      total_memories: 0,
      total_notes: 0,
      total_hubs: 0,
      total_tags: 0,
      total_concepts: 0,
      total_nodes: 0,
      total_edges: 0,
    },
  });
  const [memories, setMemories] = useState<MemoryFact[]>([]);
  const [notes, setNotes] = useState<NoteEntry[]>([]);
  const [loading, setLoading] = useState(false);

  const [formation, setFormation] = useState<FormationMode>(loadFormation);
  const [settings, setSettings] = useState<NeuronGraphSettings>(loadSettings);
  const [levelFilter, setLevelFilter] = useState<LevelFilter>('all');

  const [settingsOpen, setSettingsOpen] = useState(false);
  const [levelsOpen, setLevelsOpen] = useState(false);
  const [directoryOpen, setDirectoryOpen] = useState(false);
  const [immersive, setImmersive] = useState(false);

  const [query, setQuery] = useState('');
  const [searchFocused, setSearchFocused] = useState(false);

  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [selectedEdgeId, setSelectedEdgeId] = useState<string | null>(null);
  const [selectedEdgeInfo, setSelectedEdgeInfo] = useState<HoverEdgeInfo | null>(null);
  const [hoverNode, setHoverNode] = useState<HoverNodeInfo | null>(null);
  const [hoverEdge, setHoverEdge] = useState<HoverEdgeInfo | null>(null);

  const [fullNote, setFullNote] = useState<NoteEntry | null>(null);
  const [loadingNote, setLoadingNote] = useState(false);

  const [growthPlaying, setGrowthPlaying] = useState(false);
  const [growthProgress, setGrowthProgress] = useState(1);
  const growthRafRef = useRef<number | null>(null);

  const [resetCameraToken, setResetCameraToken] = useState(0);
  const [snapshotToken, setSnapshotToken] = useState(0);

  const searchInputRef = useRef<HTMLInputElement>(null);

  // Persist visual settings
  useEffect(() => {
    try {
      localStorage.setItem('luna.mindSettings.v1', JSON.stringify(settings));
    } catch {
      // ignore
    }
  }, [settings]);

  useEffect(() => {
    try {
      localStorage.setItem('luna.mindFormation.v1', formation);
    } catch {
      // ignore
    }
  }, [formation]);

  const performLoad = async (term: string) => {
    setLoading(true);
    try {
      const g = await onGetKnowledgeGraph(term);
      setGraph(g);
      if (g.memories && g.notes) {
        setMemories(g.memories);
        setNotes(g.notes);
      } else {
        const [m, n] = await Promise.all([onSearchMemories(term), onSearchNotes(term)]);
        setMemories(m);
        setNotes(n);
      }
    } catch (err) {
      console.error(err);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    performLoad('');
  }, []);

  // Chronological "Watch it grow" animation timer
  useEffect(() => {
    if (!growthPlaying) {
      if (growthRafRef.current !== null) cancelAnimationFrame(growthRafRef.current);
      setGrowthProgress(1);
      return;
    }
    const start = performance.now();
    const duration = 6200;
    const tick = (now: number) => {
      const t = Math.min(1, (now - start) / duration);
      // Ease out slightly for dramatic arrival
      const eased = 1 - Math.pow(1 - t, 1.35);
      setGrowthProgress(eased);
      if (t < 1) {
        growthRafRef.current = requestAnimationFrame(tick);
      } else {
        setGrowthPlaying(false);
      }
    };
    setGrowthProgress(0);
    growthRafRef.current = requestAnimationFrame(tick);
    return () => {
      if (growthRafRef.current !== null) cancelAnimationFrame(growthRafRef.current);
    };
  }, [growthPlaying]);

  // Escape closes popovers / selection / immersive mode cleanly
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (settingsOpen) {
          setSettingsOpen(false);
        } else if (levelsOpen) {
          setLevelsOpen(false);
        } else if (directoryOpen) {
          setDirectoryOpen(false);
        } else if (selectedNodeId || selectedEdgeId) {
          setSelectedNodeId(null);
          setSelectedEdgeId(null);
          setSelectedEdgeInfo(null);
        } else if (immersive) {
          setImmersive(false);
        }
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [settingsOpen, levelsOpen, directoryOpen, selectedNodeId, selectedEdgeId, immersive]);

  const nodeById = useMemo(
    () => new Map<string, KnowledgeNode>(graph.nodes.map((n) => [n.id, n])),
    [graph.nodes]
  );

  // Filter graph by depth level
  const { visibleNodes, visibleEdges } = useMemo(() => {
    if (levelFilter === 'all') {
      return { visibleNodes: graph.nodes, visibleEdges: graph.edges };
    }
    const allowed = new Set<string>();
    for (const n of graph.nodes) {
      if (levelFilter === 'hubs_notes') {
        if (n.kind === 'hub' || n.kind === 'note') allowed.add(n.id);
      } else if (levelFilter === 'core') {
        if (n.kind === 'hub' || n.degree >= 2) allowed.add(n.id);
      }
    }
    const edges = graph.edges.filter((e) => allowed.has(e.source) && allowed.has(e.target));
    const nodes = graph.nodes.filter((n) => allowed.has(n.id));
    return { visibleNodes: nodes, visibleEdges: edges };
  }, [graph, levelFilter]);

  // Instant client-side search suggestions (above bottom bar)
  const trimmedQuery = query.trim().toLowerCase();
  const searchMatches = useMemo(() => {
    if (!trimmedQuery) return [];
    const hits: Array<{ node: KnowledgeNode; score: number }> = [];
    for (const n of visibleNodes) {
      const label = n.label.toLowerCase();
      const preview = (n.preview || '').toLowerCase();
      const tags = (n.tags || []).join(' ').toLowerCase();
      let score = 0;
      if (label === trimmedQuery) score = 100;
      else if (label.startsWith(trimmedQuery)) score = 70;
      else if (label.includes(trimmedQuery)) score = 50;
      else if (tags.includes(trimmedQuery)) score = 35;
      else if (preview.includes(trimmedQuery)) score = 20;
      if (score > 0) hits.push({ node: n, score: score + Math.min(10, n.degree) });
    }
    hits.sort((a, b) => b.score - a.score);
    return hits.map((h) => h.node);
  }, [visibleNodes, trimmedQuery]);

  const matchingIds = useMemo(() => {
    if (!trimmedQuery) return null;
    return new Set(searchMatches.map((n) => n.id));
  }, [trimmedQuery, searchMatches]);

  const selectedNode = useMemo(
    () => (selectedNodeId ? nodeById.get(selectedNodeId) || null : null),
    [selectedNodeId, nodeById]
  );

  // Fetch full Markdown note when a note is selected
  useEffect(() => {
    if (!selectedNode || selectedNode.kind !== 'note' || !selectedNode.ref_id) {
      setFullNote(null);
      return;
    }
    const existing = notes.find((n) => n.id === selectedNode.ref_id);
    if (existing?.body && existing.body.length > 0) setFullNote(existing);
    setLoadingNote(true);
    onGetNote(selectedNode.ref_id)
      .then((fetched) => setFullNote(fetched))
      .catch(() => {})
      .finally(() => setLoadingNote(false));
  }, [selectedNode?.id]);

  const selectedMemoryRecord = useMemo(() => {
    if (!selectedNode || selectedNode.kind !== 'memory' || !selectedNode.ref_id) return null;
    return memories.find((m) => m.id === selectedNode.ref_id) || null;
  }, [selectedNode, memories]);

  const selectedConnections = useMemo(() => {
    if (!selectedNodeId) return [];
    const list: Array<{ node: KnowledgeNode; edge: KnowledgeEdge }> = [];
    for (const edge of graph.edges) {
      if (edge.source === selectedNodeId) {
        const other = nodeById.get(edge.target);
        if (other) list.push({ node: other, edge });
      } else if (edge.target === selectedNodeId) {
        const other = nodeById.get(edge.source);
        if (other) list.push({ node: other, edge });
      }
    }
    return list;
  }, [selectedNodeId, graph.edges, nodeById]);

  const activeAccentHex =
    settings.colorBy === 'mono'
      ? rgbToCss(settings.monoRgb, 1)
      : '#f8fafc';

  const nodeAccentCss = (node: KnowledgeNode) => {
    const rgb = resolveParticleColor(
      settings.colorBy,
      settings.monoRgb,
      node.cluster,
      node.category,
      node.kind,
      0.55
    );
    return rgbToCss(rgb, 1);
  };

  const handleSelectSuggestion = (nodeId: string) => {
    setSelectedEdgeId(null);
    setSelectedEdgeInfo(null);
    setSelectedNodeId(nodeId);
    setSearchFocused(false);
    setSettingsOpen(false);
    setLevelsOpen(false);
  };

  const handleAskSubmit = (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    if (searchMatches.length > 0) {
      handleSelectSuggestion(searchMatches[0].id);
    } else {
      performLoad(query);
    }
  };

  const handleSelectEdge = (edgeId: string | null, info?: HoverEdgeInfo | null) => {
    setSelectedEdgeId(edgeId);
    setSelectedEdgeInfo(info || null);
    if (edgeId) {
      setSelectedNodeId(null);
      setSettingsOpen(false);
      setLevelsOpen(false);
    }
  };

  const handleSelectNode = (nodeId: string | null) => {
    setSelectedNodeId(nodeId);
    if (nodeId) {
      setSelectedEdgeId(null);
      setSelectedEdgeInfo(null);
      setSettingsOpen(false);
      setLevelsOpen(false);
    }
  };

  const selectedMonoHex =
    MONO_SWATCHES.find(
      (s) =>
        s.rgb[0] === settings.monoRgb[0] &&
        s.rgb[1] === settings.monoRgb[1] &&
        s.rgb[2] === settings.monoRgb[2]
    )?.hex || MONO_SWATCHES[4].hex;

  const showSuggestions = searchFocused && trimmedQuery.length > 0;
  const activeHoverTooltip = !selectedNodeId && !selectedEdgeId && (hoverNode || hoverEdge);

  return (
    <div className={`mind-shell ${immersive ? 'is-immersive' : ''}`}>
      {/* Full-bleed pitch-black 3D visualization canvas */}
      <NeuronGraph
        nodes={visibleNodes}
        edges={visibleEdges}
        formation={formation}
        settings={settings}
        selectedNodeId={selectedNodeId}
        selectedEdgeId={selectedEdgeId}
        matchingIds={matchingIds}
        growthPlaying={growthPlaying}
        growthProgress={growthProgress}
        resetCameraToken={resetCameraToken}
        snapshotToken={snapshotToken}
        onSelectNode={handleSelectNode}
        onSelectEdge={handleSelectEdge}
        onHoverNode={setHoverNode}
        onHoverEdge={setHoverEdge}
      />

      {/* Empty data state (floating, unobtrusive) */}
      {!loading && graph.nodes.length === 0 && (
        <div className="mind-empty-overlay">
          <div className="mind-empty-title">No memories stored yet</div>
          <div className="mind-empty-copy">
            Save a note or chat with Luna to watch your memory map come alive.
          </div>
          <button
            type="button"
            className="mind-btn"
            onClick={() => performLoad('')}
          >
            <RefreshCw size={12} />
            <span>Reload</span>
          </button>
        </div>
      )}

      {/* Top-Left minimal chrome */}
      <div className="mind-hud-tl">
        {!sidebarOpen && !immersive && (
          <button
            type="button"
            className="mind-icon-btn"
            onClick={onToggleSidebar}
            title="Open sidebar"
            aria-label="Open sidebar"
          >
            <PanelLeft size={14} />
          </button>
        )}
        <span className="mind-wordmark">Memory</span>
        <span className="mind-stats-inline tabular-nums">
          {settings.privateMode
            ? '•• · •• links'
            : `${visibleNodes.length} · ${visibleEdges.length} links`}
        </span>
        <button
          type="button"
          className="mind-icon-btn"
          onClick={() => setImmersive((v) => !v)}
          title={immersive ? 'Exit full screen (Esc)' : 'Expand full screen'}
          aria-label={immersive ? 'Exit full screen' : 'Expand full screen'}
        >
          {immersive ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
        </button>
      </div>

      {/* Top-Right exact 3 sharp buttons */}
      <div className="mind-hud-tr">
        <button
          type="button"
          className={`mind-btn ${growthPlaying ? 'is-active' : ''}`}
          onClick={() => setGrowthPlaying((v) => !v)}
          title="Replay chronological memory growth"
        >
          {growthPlaying ? <Square size={10} /> : <Play size={10} />}
          <span>{growthPlaying ? 'Stop' : 'Watch it grow'}</span>
        </button>

        <div className="mind-popover-anchor">
          <button
            type="button"
            className={`mind-btn ${levelsOpen ? 'is-active' : ''}`}
            onClick={() => {
              setLevelsOpen((v) => !v);
              setSettingsOpen(false);
            }}
          >
            <span>Levels</span>
          </button>

          {levelsOpen && (
            <div className="mind-panel mind-levels-panel">
              <div className="mind-panel-head">
                <span>View depth</span>
                <button
                  type="button"
                  className="mind-panel-close"
                  onClick={() => setLevelsOpen(false)}
                  aria-label="Close levels"
                >
                  <X size={13} />
                </button>
              </div>
              <div className="mind-seg-col">
                {(
                  [
                    ['all', 'All memories & notes', `${graph.nodes.length}`],
                    ['hubs_notes', 'Hubs & notes only', `${graph.stats.total_hubs + graph.stats.total_notes}`],
                    ['core', 'Core connected (2+ links)', `${graph.nodes.filter((n) => n.kind === 'hub' || n.degree >= 2).length}`],
                  ] as Array<[LevelFilter, string, string]>
                ).map(([id, label, count]) => (
                  <button
                    key={id}
                    type="button"
                    className={`mind-level-row ${levelFilter === id ? 'is-active' : ''}`}
                    onClick={() => {
                      setLevelFilter(id);
                      setLevelsOpen(false);
                    }}
                  >
                    <span>{label}</span>
                    <span className="tabular-nums mind-dim">{count}</span>
                  </button>
                ))}
              </div>
              <div className="mind-panel-divider" />
              <div className="mind-levels-actions">
                <button
                  type="button"
                  className="mind-btn mind-btn-full"
                  onClick={() => {
                    setLevelsOpen(false);
                    setDirectoryOpen(true);
                  }}
                >
                  <List size={12} />
                  <span>Open list</span>
                </button>
                <button
                  type="button"
                  className="mind-btn mind-btn-full"
                  onClick={() => {
                    setLevelsOpen(false);
                    setResetCameraToken((n) => n + 1);
                  }}
                >
                  <span>Reset view</span>
                </button>
                <button
                  type="button"
                  className="mind-btn mind-btn-full"
                  onClick={() => {
                    setLevelsOpen(false);
                    performLoad(query);
                  }}
                  disabled={loading}
                >
                  <RefreshCw size={12} className={loading ? 'spin' : ''} />
                  <span>Refresh</span>
                </button>
              </div>
            </div>
          )}
        </div>

        <div className="mind-popover-anchor">
          <button
            type="button"
            className={`mind-btn ${settingsOpen ? 'is-active' : ''}`}
            onClick={() => {
              setSettingsOpen((v) => !v);
              setLevelsOpen(false);
            }}
          >
            <span>Settings</span>
          </button>

          {settingsOpen && (
            <div className="mind-panel mind-settings-panel">
              <div className="mind-panel-head">
                <span>Settings</span>
                <button
                  type="button"
                  className="mind-panel-close"
                  onClick={() => setSettingsOpen(false)}
                  aria-label="Close settings"
                >
                  <X size={13} />
                </button>
              </div>

              <div className="mind-setting-group">
                <div className="mind-setting-label">Colour the dots by</div>
                <div className="mind-seg-row">
                  {COLOR_MODES.map((m) => (
                    <button
                      key={m.id}
                      type="button"
                      className={`mind-chip ${settings.colorBy === m.id ? 'is-active' : ''}`}
                      onClick={() => setSettings((s) => ({ ...s, colorBy: m.id }))}
                    >
                      {m.label}
                    </button>
                  ))}
                </div>
                {settings.colorBy === 'mono' && (
                  <div className="mind-swatch-row">
                    {MONO_SWATCHES.map((sw) => (
                      <button
                        key={sw.id}
                        type="button"
                        className={`mind-swatch ${selectedMonoHex === sw.hex ? 'is-active' : ''}`}
                        style={{ backgroundColor: sw.hex }}
                        title={sw.label}
                        aria-label={`Set colour to ${sw.label}`}
                        onClick={() =>
                          setSettings((s) => ({ ...s, monoRgb: [...sw.rgb] as [number, number, number] }))
                        }
                      />
                    ))}
                  </div>
                )}
              </div>

              <div className="mind-setting-group">
                <div className="mind-setting-label">Show</div>
                <div className="mind-seg-row">
                  <button
                    type="button"
                    className={`mind-chip ${settings.showLinks ? 'is-active' : ''}`}
                    onClick={() => setSettings((s) => ({ ...s, showLinks: !s.showLinks }))}
                  >
                    Links
                  </button>
                  <button
                    type="button"
                    className={`mind-chip ${settings.showNames ? 'is-active' : ''}`}
                    onClick={() => setSettings((s) => ({ ...s, showNames: !s.showNames }))}
                  >
                    Names
                  </button>
                  <button
                    type="button"
                    className={`mind-chip ${settings.showSymbols ? 'is-active' : ''}`}
                    onClick={() => setSettings((s) => ({ ...s, showSymbols: !s.showSymbols }))}
                  >
                    Symbols
                  </button>
                </div>
              </div>

              <div className="mind-slider-group">
                <div className="mind-slider-head">
                  <span>Motion</span>
                  <span className="tabular-nums">{settings.motion.toFixed(1)}</span>
                </div>
                <input
                  type="range"
                  min={0}
                  max={2}
                  step={0.1}
                  value={settings.motion}
                  className="mind-range"
                  onChange={(e) =>
                    setSettings((s) => ({ ...s, motion: Number(e.target.value) }))
                  }
                />
              </div>

              <div className="mind-slider-group">
                <div className="mind-slider-head">
                  <span>Dot size</span>
                  <span className="tabular-nums">{settings.dotSize.toFixed(1)}</span>
                </div>
                <input
                  type="range"
                  min={0.5}
                  max={2.4}
                  step={0.1}
                  value={settings.dotSize}
                  className="mind-range"
                  onChange={(e) =>
                    setSettings((s) => ({ ...s, dotSize: Number(e.target.value) }))
                  }
                />
                <div className="mind-setting-hint">Bigger dot = used more.</div>
              </div>

              <div className="mind-slider-group">
                <div className="mind-slider-head">
                  <span>Glow</span>
                  <span className="tabular-nums">{settings.glow.toFixed(1)}</span>
                </div>
                <input
                  type="range"
                  min={0}
                  max={2.5}
                  step={0.1}
                  value={settings.glow}
                  className="mind-range"
                  onChange={(e) =>
                    setSettings((s) => ({ ...s, glow: Number(e.target.value) }))
                  }
                />
              </div>

              <div className="mind-panel-divider" />

              <div className="mind-toggle-row">
                <div>
                  <div className="mind-toggle-title">Dust</div>
                  <div className="mind-setting-hint">Small specks drifting in the dark</div>
                </div>
                <button
                  type="button"
                  className={`mind-toggle-btn ${settings.dust ? 'is-on' : ''}`}
                  onClick={() => setSettings((s) => ({ ...s, dust: !s.dust }))}
                >
                  {settings.dust ? 'On' : 'Off'}
                </button>
              </div>

              <div className="mind-toggle-row">
                <div>
                  <div className="mind-toggle-title">Simple view</div>
                  <div className="mind-setting-hint">Lighter on a slow device</div>
                </div>
                <button
                  type="button"
                  className={`mind-toggle-btn ${settings.simpleView ? 'is-on' : ''}`}
                  onClick={() => setSettings((s) => ({ ...s, simpleView: !s.simpleView }))}
                >
                  {settings.simpleView ? 'On' : 'Off'}
                </button>
              </div>

              <div className="mind-toggle-row">
                <div>
                  <div className="mind-toggle-title">Private mode</div>
                  <div className="mind-setting-hint">
                    For screen recording: hides private info on this device
                  </div>
                </div>
                <button
                  type="button"
                  className={`mind-toggle-btn ${settings.privateMode ? 'is-on' : ''}`}
                  onClick={() => setSettings((s) => ({ ...s, privateMode: !s.privateMode }))}
                >
                  {settings.privateMode ? 'On' : 'Off'}
                </button>
              </div>
            </div>
          )}
        </div>
      </div>

      {/* Hover Tooltip — ONLY pops up while hovering a dot or link */}
      {activeHoverTooltip && hoverNode && (
        <div
          className="mind-hover-tip"
          style={{
            left: Math.min(window.innerWidth - 290, Math.max(14, hoverNode.x + 18)),
            top: Math.max(56, Math.min(window.innerHeight - 90, hoverNode.y - 26)),
          }}
        >
          <div className="mind-hover-title">
            {maskText(hoverNode.node.label, settings.privateMode)}
          </div>
          <div className="mind-hover-sub">
            {formatCategoryTitle(hoverNode.node.category)} · {hoverNode.linkCount} links
          </div>
        </div>
      )}

      {activeHoverTooltip && !hoverNode && hoverEdge && (
        <div
          className="mind-hover-tip"
          style={{
            left: Math.min(window.innerWidth - 310, Math.max(14, hoverEdge.x + 16)),
            top: Math.max(56, Math.min(window.innerHeight - 90, hoverEdge.y - 30)),
          }}
        >
          <div className="mind-hover-title">
            {settings.privateMode
              ? '•••• ↔ ••••'
              : `${hoverEdge.source.label} ↔ ${hoverEdge.target.label}`}
          </div>
          <div className="mind-hover-sub">
            {maskText(hoverEdge.edge.reason || hoverEdge.edge.relation, settings.privateMode)}
          </div>
        </div>
      )}

      {/* Selected Link Popup (appears only when clicking a link) */}
      {selectedEdgeInfo && !selectedNode && (
        <div className="mind-panel mind-edge-popup">
          <div className="mind-panel-head">
            <span className="mind-dim">
              Link · {selectedEdgeInfo.edge.relation.replace(/_/g, ' ')}
            </span>
            <button
              type="button"
              className="mind-panel-close"
              onClick={() => {
                setSelectedEdgeId(null);
                setSelectedEdgeInfo(null);
              }}
              aria-label="Close link detail"
            >
              <X size={13} />
            </button>
          </div>

          <div className="mind-edge-endpoints">
            <span className="mind-edge-node">
              {maskText(selectedEdgeInfo.source.label, settings.privateMode)}
            </span>
            <span className="mind-dim">↔</span>
            <span className="mind-edge-node">
              {maskText(selectedEdgeInfo.target.label, settings.privateMode)}
            </span>
          </div>

          <div className="mind-edge-reason">
            {maskText(
              selectedEdgeInfo.edge.reason || `Connected via ${selectedEdgeInfo.edge.relation}`,
              settings.privateMode
            )}
          </div>

          <div className="mind-edge-meta">
            <span>{selectedEdgeInfo.edge.confidence}</span>
            <span>strength {Math.round(selectedEdgeInfo.edge.weight * 100)}%</span>
          </div>

          <div className="mind-edge-actions">
            <button
              type="button"
              className="mind-btn mind-btn-full"
              onClick={() => handleSelectSuggestion(selectedEdgeInfo.source.id)}
            >
              <span>Open source</span>
              <ArrowUpRight size={11} />
            </button>
            <button
              type="button"
              className="mind-btn mind-btn-full"
              onClick={() => handleSelectSuggestion(selectedEdgeInfo.target.id)}
            >
              <span>Open target</span>
              <ArrowUpRight size={11} />
            </button>
          </div>
        </div>
      )}

      {/* Selected Node / Note / Hub Floating Popup Drawer (ONLY opens on click/select!) */}
      {selectedNode && (
        <aside className="mind-panel mind-detail-drawer" role="dialog" aria-label={selectedNode.label}>
          <div className="mind-detail-head">
            <div className="mind-detail-badge" style={{ borderColor: nodeAccentCss(selectedNode), color: nodeAccentCss(selectedNode) }}>
              <span
                className="mind-detail-dot"
                style={{ backgroundColor: nodeAccentCss(selectedNode) }}
              />
            </div>
            <div className="mind-detail-title-wrap">
              <div className="mind-detail-crumb">
                {formatCategoryTitle(selectedNode.category)}
                {selectedNode.meta.project ? ` · ${maskText(selectedNode.meta.project, settings.privateMode)}` : ''}
              </div>
              <h2 className="mind-detail-title">
                {maskText(selectedNode.label, settings.privateMode)}
              </h2>
            </div>
            <button
              type="button"
              className="mind-panel-close"
              onClick={() => setSelectedNodeId(null)}
              aria-label="Close detail panel"
            >
              <X size={14} />
            </button>
          </div>

          {/* Hub corner-bracket KPI summary (matches reference 00:04.0) */}
          {selectedNode.kind === 'hub' && (
            <div className="mind-kpi-strip">
              <div className="mind-kpi-cell">
                <span className="mind-kpi-k">Nodes</span>
                <span className="mind-kpi-v tabular-nums">
                  {graph.nodes.filter((n) => n.cluster === selectedNode.cluster && n.id !== selectedNode.id).length}
                </span>
              </div>
              <div className="mind-kpi-cell">
                <span className="mind-kpi-k">Links</span>
                <span className="mind-kpi-v tabular-nums">{selectedConnections.length}</span>
              </div>
              <div className="mind-kpi-cell">
                <span className="mind-kpi-k">Updated</span>
                <span className="mind-kpi-v">{formatShortDate(selectedNode.updated_at)}</span>
              </div>
            </div>
          )}

          {/* Scrollable detail body */}
          <div className="mind-detail-body">
            {selectedNode.kind === 'note' ? (
              loadingNote && !fullNote ? (
                <div className="mind-dim">Loading note…</div>
              ) : (
                <div className={`mind-markdown ${settings.privateMode ? 'is-masked' : ''}`}>
                  <MarkdownContent
                    content={fullNote?.body || selectedNode.preview || 'Empty note.'}
                  />
                </div>
              )
            ) : selectedNode.kind === 'memory' ? (
              <div className="mind-memory-copy">
                <p className="mind-prose">
                  {settings.privateMode
                    ? 'Private mode is active. Content hidden for screen recording.'
                    : selectedMemoryRecord
                    ? memoryPrimaryText(selectedMemoryRecord)
                    : selectedNode.preview}
                </p>

                <div className="mind-meta-callout">
                  <div className="mind-meta-callout-label">Details</div>
                  {selectedNode.meta.subject && (
                    <div className="mind-meta-line">
                      <span className="mind-dim">subject</span>{' '}
                      <span>{maskText(selectedNode.meta.subject, settings.privateMode)}</span>
                    </div>
                  )}
                  {selectedNode.meta.predicate && (
                    <div className="mind-meta-line">
                      <span className="mind-dim">predicate</span>{' '}
                      <span>{maskText(selectedNode.meta.predicate, settings.privateMode)}</span>
                    </div>
                  )}
                  {selectedNode.meta.path && (
                    <div className="mind-meta-line">
                      <span className="mind-dim">path</span>{' '}
                      <span>{maskText(selectedNode.meta.path, settings.privateMode)}</span>
                    </div>
                  )}
                  {selectedNode.meta.confidence !== undefined &&
                    selectedNode.meta.confidence !== null && (
                      <div className="mind-meta-line">
                        <span className="mind-dim">confidence</span>{' '}
                        <span>{Math.round(selectedNode.meta.confidence * 100)}%</span>
                      </div>
                    )}
                </div>
              </div>
            ) : (
              <p className="mind-prose">
                {maskText(selectedNode.preview, settings.privateMode)}
              </p>
            )}

            {selectedNode.tags.length > 0 && !settings.privateMode && (
              <div className="mind-tags">
                {selectedNode.tags.map((t) => (
                  <span key={t} className="mind-tag">#{t}</span>
                ))}
              </div>
            )}

            <div className="mind-detail-footer-meta">
              <span className="tabular-nums">
                <GitBranch size={11} /> {selectedConnections.length} links
              </span>
              {selectedNode.updated_at && (
                <span>{formatShortDate(selectedNode.updated_at)}</span>
              )}
            </div>

            {selectedConnections.length > 0 && (
              <div className="mind-links-list">
                {selectedConnections.map(({ node, edge }) => (
                  <button
                    key={`${edge.id}-${node.id}`}
                    type="button"
                    className="mind-link-row"
                    onClick={() => handleSelectSuggestion(node.id)}
                  >
                    <span
                      className="mind-link-dot"
                      style={{ backgroundColor: nodeAccentCss(node) }}
                    />
                    <div className="mind-link-text">
                      <span className="mind-link-title">
                        {maskText(node.label, settings.privateMode)}
                      </span>
                      <span className="mind-link-reason">
                        {maskText(edge.reason || edge.relation, settings.privateMode)}
                      </span>
                    </div>
                    <ArrowUpRight size={12} className="mind-dim" />
                  </button>
                ))}
              </div>
            )}
          </div>
        </aside>
      )}

      {/* Optional On-Demand Directory Drawer (never shown unless user clicks Levels -> Open list) */}
      {directoryOpen && (
        <aside className="mind-panel mind-directory-drawer" role="dialog" aria-label="Memory list">
          <div className="mind-panel-head">
            <span>All entries ({visibleNodes.length})</span>
            <button
              type="button"
              className="mind-panel-close"
              onClick={() => setDirectoryOpen(false)}
              aria-label="Close list"
            >
              <X size={13} />
            </button>
          </div>
          <div className="mind-directory-scroll">
            {memories.map((m, i) => (
              <button
                key={m.id || i}
                type="button"
                className="mind-link-row"
                onClick={() => {
                  if (m.id) handleSelectSuggestion(`mem:${m.id}`);
                  setDirectoryOpen(false);
                }}
              >
                <span className="mind-link-dot" style={{ backgroundColor: '#60a5fa' }} />
                <div className="mind-link-text">
                  <span className="mind-link-title">
                    {maskText(memoryPrimaryText(m), settings.privateMode)}
                  </span>
                  <span className="mind-link-reason">
                    {formatCategoryTitle(m.category)} · {formatShortDate(m.updated_at)}
                  </span>
                </div>
              </button>
            ))}
            {notes.map((n, i) => (
              <button
                key={n.id || i}
                type="button"
                className="mind-link-row"
                onClick={() => {
                  if (n.id) handleSelectSuggestion(`note:${n.id}`);
                  setDirectoryOpen(false);
                }}
              >
                <span className="mind-link-dot" style={{ backgroundColor: '#facc15' }} />
                <div className="mind-link-text">
                  <span className="mind-link-title">
                    {maskText(n.title, settings.privateMode)}
                  </span>
                  <span className="mind-link-reason">
                    Note · {formatShortDate(n.updated_at)}
                  </span>
                </div>
              </button>
            ))}
          </div>
        </aside>
      )}

      {/* Bottom Floating Search Bar + Formation Switcher (exact reference layout) */}
      <div className="mind-bottom-dock">
        {showSuggestions && (
          <div className="mind-suggestions">
            {searchMatches.length === 0 ? (
              <div className="mind-suggestion-empty">No matching memories or notes.</div>
            ) : (
              searchMatches.slice(0, 6).map((n) => (
                <button
                  key={n.id}
                  type="button"
                  className="mind-suggestion-row"
                  onMouseDown={(e) => {
                    e.preventDefault();
                    handleSelectSuggestion(n.id);
                  }}
                >
                  <span className="mind-suggestion-label">
                    {maskText(n.label, settings.privateMode)}
                  </span>
                  <span className="mind-suggestion-kind">{formatKindLabel(n)}</span>
                </button>
              ))
            )}
          </div>
        )}

        <form className="mind-search-form" onSubmit={handleAskSubmit}>
          <div className="mind-search-box">
            <input
              ref={searchInputRef}
              type="text"
              className="mind-search-input"
              placeholder="Ask or search your memory…"
              value={query}
              onFocus={() => setSearchFocused(true)}
              onBlur={() => setTimeout(() => setSearchFocused(false), 120)}
              onChange={(e) => setQuery(e.target.value)}
            />
            {query && (
              <button
                type="button"
                className="mind-search-clear"
                onClick={() => {
                  setQuery('');
                  performLoad('');
                  searchInputRef.current?.focus();
                }}
                aria-label="Clear search"
              >
                <X size={12} />
              </button>
            )}
          </div>
          <button type="submit" className="mind-btn mind-ask-btn" disabled={loading}>
            Ask
          </button>
        </form>

        <div className="mind-formation-bar" role="tablist" aria-label="Memory visualization shape">
          {FORMATIONS.map((f) => {
            const active = formation === f.id;
            return (
              <button
                key={f.id}
                type="button"
                role="tab"
                aria-selected={active}
                className={`mind-formation-btn ${active ? 'is-active' : ''}`}
                style={active ? { borderBottomColor: activeAccentHex } : undefined}
                onClick={() => setFormation(f.id)}
              >
                {f.label}
              </button>
            );
          })}
          <button
            type="button"
            className="mind-formation-btn mind-snapshot-btn"
            onClick={() => setSnapshotToken((n) => n + 1)}
            title="Save PNG snapshot"
          >
            <Camera size={11} />
            <span>snapshot</span>
          </button>
        </div>
      </div>
    </div>
  );
};
