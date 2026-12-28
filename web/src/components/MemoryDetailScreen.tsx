import React, { useMemo, useState } from 'react';
import type {
  KnowledgeEdge,
  KnowledgeGraphResponse,
  KnowledgeNode,
  MemoryFact,
  NoteEntry,
} from '../types';
import { MarkdownContent } from './MarkdownContent';
import {
  ArrowLeft,
  ArrowUpRight,
  GitBranch,
  Search,
  Sparkles,
  X,
  FolderOpen,
  Clock,
  Tag,
  Crosshair,
  Link2,
} from 'lucide-react';

export type DetailTarget =
  | { kind: 'node'; nodeId: string }
  | { kind: 'edge'; edgeId: string };

interface MemoryDetailScreenProps {
  target: DetailTarget;
  history: DetailTarget[];
  graph: KnowledgeGraphResponse;
  memories: MemoryFact[];
  notes: NoteEntry[];
  fullNote: NoteEntry | null;
  loadingNote: boolean;
  privateMode: boolean;
  nodeAccentCss: (node: KnowledgeNode) => string;
  onBack: () => void;
  onJumpTo: (target: DetailTarget) => void;
  onViewOnMap: (target: DetailTarget) => void;
  onClose: () => void;
}

interface ParsedMemory {
  core: string;
  why?: string;
  insteadOf?: string;
  rule?: string;
}

/**
 * Parse the high-signal memory format:
 * `<fact or decision> — Why: <rationale> | Instead of: <alt> | Rule: <rule>`
 * Falls back cleanly to `{ core: raw }` for older free-form cards.
 */
function parseStructuredMemory(raw: string): ParsedMemory {
  const trimmed = raw.trim();
  if (!trimmed) return { core: '' };

  const dashIdx = trimmed.indexOf(' — ');
  const altDashIdx = dashIdx >= 0 ? dashIdx : trimmed.indexOf(' - Why:');
  if (altDashIdx < 0) {
    return { core: trimmed };
  }

  const core = trimmed.slice(0, altDashIdx).trim();
  const tail = trimmed
    .slice(altDashIdx + (trimmed.startsWith(' — ', altDashIdx) ? 3 : 3))
    .trim();

  const result: ParsedMemory = { core: core || trimmed };
  const segments = tail.split(/\s*\|\s*/);
  let matchedAny = false;
  for (const seg of segments) {
    const low = seg.toLowerCase();
    if (low.startsWith('why:')) {
      result.why = seg.slice(4).trim();
      matchedAny = true;
    } else if (low.startsWith('instead of:')) {
      result.insteadOf = seg.slice(11).trim();
      matchedAny = true;
    } else if (low.startsWith('rule:')) {
      result.rule = seg.slice(5).trim();
      matchedAny = true;
    }
  }
  return matchedAny ? result : { core: trimmed };
}

function maskText(text: string, privateMode: boolean): string {
  if (!privateMode) return text;
  if (!text) return '';
  return '••••••••••';
}

function formatCategoryTitle(cat?: string): string {
  switch (cat) {
    case 'workflow_rule':
      return 'Workflow rule';
    case 'user_profile':
      return 'Profile';
    case 'preference':
      return 'Preference';
    case 'code_pattern':
      return 'Code pattern';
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
  return dt.toLocaleDateString(undefined, {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
  });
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

export const MemoryDetailScreen: React.FC<MemoryDetailScreenProps> = ({
  target,
  history,
  graph,
  memories,
  notes,
  fullNote,
  loadingNote,
  privateMode,
  nodeAccentCss,
  onBack,
  onJumpTo,
  onViewOnMap,
  onClose,
}) => {
  const [topicFilter, setTopicFilter] = useState('');

  const nodeById = useMemo(
    () => new Map<string, KnowledgeNode>(graph.nodes.map((n) => [n.id, n])),
    [graph.nodes]
  );

  const edgeById = useMemo(
    () => new Map<string, KnowledgeEdge>(graph.edges.map((e) => [e.id, e])),
    [graph.edges]
  );

  const memoryById = useMemo(
    () =>
      new Map<string, MemoryFact>(
        memories.filter((m) => m.id).map((m) => [m.id as string, m])
      ),
    [memories]
  );

  const activeNode =
    target.kind === 'node' ? nodeById.get(target.nodeId) || null : null;
  const activeEdge =
    target.kind === 'edge' ? edgeById.get(target.edgeId) || null : null;

  const activeEdgeSource = activeEdge
    ? nodeById.get(activeEdge.source) || null
    : null;
  const activeEdgeTarget = activeEdge
    ? nodeById.get(activeEdge.target) || null
    : null;

  const accent = useMemo(() => {
    if (activeNode) return nodeAccentCss(activeNode);
    if (activeEdgeSource) return nodeAccentCss(activeEdgeSource);
    return '#f8fafc';
  }, [activeNode, activeEdgeSource, nodeAccentCss]);

  const connectionsFor = (nodeId: string) => {
    const out: Array<{ node: KnowledgeNode; edge: KnowledgeEdge }> = [];
    for (const edge of graph.edges) {
      if (edge.source === nodeId) {
        const other = nodeById.get(edge.target);
        if (other) out.push({ node: other, edge });
      } else if (edge.target === nodeId) {
        const other = nodeById.get(edge.source);
        if (other) out.push({ node: other, edge });
      }
    }
    return out;
  };

  const activeConnections = useMemo(
    () => (activeNode ? connectionsFor(activeNode.id) : []),
    [activeNode, graph.edges, nodeById]
  );

  const sharedNeighbors = useMemo(() => {
    if (!activeEdgeSource || !activeEdgeTarget) return [];
    const srcIds = new Set(
      connectionsFor(activeEdgeSource.id).map((c) => c.node.id)
    );
    const seen = new Set<string>();
    const shared: KnowledgeNode[] = [];
    for (const c of connectionsFor(activeEdgeTarget.id)) {
      if (
        c.node.id !== activeEdgeSource.id &&
        c.node.id !== activeEdgeTarget.id &&
        srcIds.has(c.node.id) &&
        !seen.has(c.node.id)
      ) {
        seen.add(c.node.id);
        shared.push(c.node);
      }
    }
    return shared;
  }, [activeEdgeSource, activeEdgeTarget, graph.edges, nodeById]);

  // Topic Hub members & cross-topic edges
  const hubData = useMemo(() => {
    if (!activeNode || activeNode.kind !== 'hub') return null;
    const members = graph.nodes.filter(
      (n) => n.cluster === activeNode.cluster && n.id !== activeNode.id
    );
    const memberIds = new Set(members.map((m) => m.id));
    memberIds.add(activeNode.id);

    const q = topicFilter.trim().toLowerCase();
    const matches = (n: KnowledgeNode) =>
      !q ||
      n.label.toLowerCase().includes(q) ||
      (n.preview || '').toLowerCase().includes(q) ||
      n.tags.some((t) => t.toLowerCase().includes(q));

    const hubMemories = members
      .filter((n) => n.kind === 'memory')
      .filter(matches);
    const rules = hubMemories.filter(
      (n) =>
        n.category === 'workflow_rule' ||
        n.category === 'user_profile' ||
        n.category === 'preference'
    );
    const facts = hubMemories.filter((n) => !rules.includes(n));
    const hubNotes = members.filter((n) => n.kind === 'note').filter(matches);
    const bridges = members
      .filter((n) => n.kind === 'tag' || n.kind === 'concept')
      .filter(matches);

    const externalLinks: Array<{ node: KnowledgeNode; edge: KnowledgeEdge }> = [];
    const seenEdge = new Set<string>();
    for (const edge of graph.edges) {
      if (seenEdge.has(edge.id)) continue;
      const srcIn = memberIds.has(edge.source);
      const dstIn = memberIds.has(edge.target);
      if (srcIn && !dstIn) {
        const other = nodeById.get(edge.target);
        if (other) {
          seenEdge.add(edge.id);
          externalLinks.push({ node: other, edge });
        }
      } else if (dstIn && !srcIn) {
        const other = nodeById.get(edge.source);
        if (other) {
          seenEdge.add(edge.id);
          externalLinks.push({ node: other, edge });
        }
      }
    }

    return { members, rules, facts, hubNotes, bridges, externalLinks };
  }, [activeNode, graph.nodes, graph.edges, nodeById, topicFilter]);

  const targetTitle = (t: DetailTarget): string => {
    if (t.kind === 'node') {
      const n = nodeById.get(t.nodeId);
      return n ? maskText(n.label, privateMode) : 'Item';
    }
    const e = edgeById.get(t.edgeId);
    return e ? e.relation.replace(/_/g, ' ') : 'Link';
  };

  if (!activeNode && !activeEdge) {
    return null;
  }

  const selectedMemoryRecord =
    activeNode && activeNode.kind === 'memory' && activeNode.ref_id
      ? memoryById.get(activeNode.ref_id) || null
      : null;

  const parsedMemory =
    activeNode && activeNode.kind === 'memory'
      ? parseStructuredMemory(
          selectedMemoryRecord
            ? memoryPrimaryText(selectedMemoryRecord)
            : activeNode.preview
        )
      : null;

  const renderCornerFrame = () => (
    <>
      <span className="mdetail-corner tl" style={{ borderColor: accent }} />
      <span className="mdetail-corner tr" style={{ borderColor: accent }} />
      <span className="mdetail-corner bl" style={{ borderColor: accent }} />
      <span className="mdetail-corner br" style={{ borderColor: accent }} />
    </>
  );

  const renderConnectionCard = (node: KnowledgeNode, edge: KnowledgeEdge) => {
    const color = nodeAccentCss(node);
    return (
      <div key={`${edge.id}-${node.id}`} className="mdetail-conn-card">
        <button
          type="button"
          className="mdetail-conn-main"
          onClick={() => onJumpTo({ kind: 'node', nodeId: node.id })}
        >
          <span className="mdetail-conn-dot" style={{ backgroundColor: color }} />
          <div className="mdetail-conn-text">
            <span className="mdetail-conn-title">
              {maskText(node.label, privateMode)}
            </span>
            <span className="mdetail-conn-sub">
              {formatCategoryTitle(node.category)} ·{' '}
              {maskText(edge.reason || edge.relation, privateMode)}
            </span>
          </div>
          <ArrowUpRight size={13} className="mind-dim" />
        </button>
        <button
          type="button"
          className="mdetail-conn-edge-btn"
          title="Inspect this link"
          aria-label="Inspect link"
          onClick={() => onJumpTo({ kind: 'edge', edgeId: edge.id })}
        >
          <Link2 size={11} />
          <span>{edge.relation.replace(/_/g, ' ')}</span>
        </button>
      </div>
    );
  };

  return (
    <div
      className="mdetail-screen"
      role="dialog"
      aria-modal="true"
      aria-label={activeNode ? activeNode.label : 'Connection detail'}
      style={
        {
          '--mdetail-accent': accent,
        } as React.CSSProperties
      }
    >
      {/* Subtle atmospheric accent glow anchored top-left */}
      <div
        className="mdetail-ambient"
        style={{
          background: `radial-gradient(52% 42% at 14% 0%, ${accent}1c 0%, transparent 72%)`,
        }}
      />

      {/* Top Navigation Chrome */}
      <header className="mdetail-topbar">
        <div className="mdetail-topbar-left">
          <button
            type="button"
            className="mind-btn"
            onClick={history.length > 0 ? onBack : onClose}
          >
            <ArrowLeft size={12} />
            <span>{history.length > 0 ? 'Back' : 'Map'}</span>
          </button>

          <nav className="mdetail-crumbs" aria-label="Memory navigation">
            <button
              type="button"
              className="mdetail-crumb-link"
              onClick={onClose}
            >
              Memory
            </button>
            {history.slice(-2).map((h, i) => (
              <React.Fragment key={`${h.kind}-${i}`}>
                <span className="mdetail-crumb-sep">/</span>
                <button
                  type="button"
                  className="mdetail-crumb-link"
                  onClick={() => onJumpTo(h)}
                >
                  {targetTitle(h)}
                </button>
              </React.Fragment>
            ))}
            <span className="mdetail-crumb-sep">/</span>
            <span className="mdetail-crumb-current">
              {targetTitle(target)}
            </span>
          </nav>
        </div>

        <div className="mdetail-topbar-right">
          <button
            type="button"
            className="mind-btn"
            onClick={() => onViewOnMap(target)}
            title="Close screen and focus on the 3D map"
          >
            <Crosshair size={12} />
            <span>View on 3D map</span>
          </button>
          <button
            type="button"
            className="mind-icon-btn"
            onClick={onClose}
            title="Close (Esc)"
            aria-label="Close"
          >
            <X size={14} />
          </button>
        </div>
      </header>

      {/* Scrollable Main Content */}
      <div className="mdetail-scroll">
        <div className="mdetail-container">
          {/* ================================================================
              1. LINK / CONNECTION SCREEN
              ================================================================ */}
          {activeEdge && activeEdgeSource && activeEdgeTarget && (
            <div className="mdetail-view">
              <div className="mdetail-hero">
                {renderCornerFrame()}
                <div className="mdetail-kicker">
                  <Link2 size={12} style={{ color: accent }} />
                  <span>
                    Connection · {activeEdge.relation.replace(/_/g, ' ')}
                  </span>
                </div>
                <h1 className="mdetail-title">
                  {maskText(
                    activeEdge.reason ||
                      `${activeEdgeSource.label} ↔ ${activeEdgeTarget.label}`,
                    privateMode
                  )}
                </h1>
                <div className="mdetail-hero-meta">
                  <span className="mdetail-meta-pill">
                    {activeEdge.confidence}
                  </span>
                  <span className="mdetail-meta-pill tabular-nums">
                    Strength {Math.round(activeEdge.weight * 100)}%
                  </span>
                  <span className="mdetail-meta-pill tabular-nums">
                    {sharedNeighbors.length} shared neighbors
                  </span>
                </div>
              </div>

              {/* Visual Bridge Diagram */}
              <div className="mdetail-bridge">
                <button
                  type="button"
                  className="mdetail-bridge-node"
                  style={{ borderColor: nodeAccentCss(activeEdgeSource) }}
                  onClick={() =>
                    onJumpTo({ kind: 'node', nodeId: activeEdgeSource.id })
                  }
                >
                  <div className="mdetail-bridge-kind">
                    <span
                      className="mdetail-conn-dot"
                      style={{
                        backgroundColor: nodeAccentCss(activeEdgeSource),
                      }}
                    />
                    <span>{formatCategoryTitle(activeEdgeSource.category)}</span>
                  </div>
                  <div className="mdetail-bridge-title">
                    {maskText(activeEdgeSource.label, privateMode)}
                  </div>
                  <p className="mdetail-bridge-preview">
                    {maskText(activeEdgeSource.preview, privateMode)}
                  </p>
                  <span className="mdetail-bridge-cta">
                    Open record <ArrowUpRight size={11} />
                  </span>
                </button>

                <div className="mdetail-bridge-connector">
                  <div className="mdetail-bridge-line" />
                  <div className="mdetail-bridge-badge">
                    <span>{activeEdge.relation.replace(/_/g, ' ')}</span>
                    <div className="mdetail-strength-track">
                      <div
                        className="mdetail-strength-fill"
                        style={{
                          width: `${Math.max(8, Math.round(activeEdge.weight * 100))}%`,
                          backgroundColor: accent,
                        }}
                      />
                    </div>
                  </div>
                  <div className="mdetail-bridge-line" />
                </div>

                <button
                  type="button"
                  className="mdetail-bridge-node"
                  style={{ borderColor: nodeAccentCss(activeEdgeTarget) }}
                  onClick={() =>
                    onJumpTo({ kind: 'node', nodeId: activeEdgeTarget.id })
                  }
                >
                  <div className="mdetail-bridge-kind">
                    <span
                      className="mdetail-conn-dot"
                      style={{
                        backgroundColor: nodeAccentCss(activeEdgeTarget),
                      }}
                    />
                    <span>{formatCategoryTitle(activeEdgeTarget.category)}</span>
                  </div>
                  <div className="mdetail-bridge-title">
                    {maskText(activeEdgeTarget.label, privateMode)}
                  </div>
                  <p className="mdetail-bridge-preview">
                    {maskText(activeEdgeTarget.preview, privateMode)}
                  </p>
                  <span className="mdetail-bridge-cta">
                    Open record <ArrowUpRight size={11} />
                  </span>
                </button>
              </div>

              {/* Shared Neighbors */}
              {sharedNeighbors.length > 0 && (
                <section className="mdetail-section">
                  <div className="mdetail-section-head">
                    <span>Shared context</span>
                    <span className="tabular-nums mind-dim">
                      {sharedNeighbors.length}
                    </span>
                  </div>
                  <div className="mdetail-card-grid">
                    {sharedNeighbors.map((n) => (
                      <button
                        key={n.id}
                        type="button"
                        className="mdetail-item-card"
                        onClick={() => onJumpTo({ kind: 'node', nodeId: n.id })}
                      >
                        <div className="mdetail-item-top">
                          <span
                            className="mdetail-conn-dot"
                            style={{ backgroundColor: nodeAccentCss(n) }}
                          />
                          <span className="mdetail-item-kind">
                            {formatCategoryTitle(n.category)}
                          </span>
                          <ArrowUpRight size={12} className="mind-dim" />
                        </div>
                        <div className="mdetail-item-title">
                          {maskText(n.label, privateMode)}
                        </div>
                        {n.preview && (
                          <div className="mdetail-item-body">
                            {maskText(n.preview, privateMode)}
                          </div>
                        )}
                      </button>
                    ))}
                  </div>
                </section>
              )}
            </div>
          )}

          {/* ================================================================
              2. TOPIC HUB SCREEN
              ================================================================ */}
          {activeNode && activeNode.kind === 'hub' && hubData && (
            <div className="mdetail-view">
              <div className="mdetail-hero">
                {renderCornerFrame()}
                <div className="mdetail-kicker">
                  <span
                    className="mdetail-glyph-dot"
                    style={{ borderColor: accent }}
                  >
                    <span style={{ backgroundColor: accent }} />
                  </span>
                  <span>
                    {formatCategoryTitle(activeNode.category)}
                    {activeNode.subtitle ? ` · ${activeNode.subtitle}` : ''}
                  </span>
                </div>
                <h1 className="mdetail-title">
                  {maskText(activeNode.label, privateMode)}
                </h1>
                {activeNode.preview && (
                  <p className="mdetail-lead">
                    {maskText(activeNode.preview, privateMode)}
                  </p>
                )}

                <div className="mdetail-kpi-row">
                  <div className="mdetail-kpi">
                    <span className="mdetail-kpi-k">Memories</span>
                    <span className="mdetail-kpi-v tabular-nums">
                      {hubData.facts.length + hubData.rules.length}
                    </span>
                  </div>
                  <div className="mdetail-kpi">
                    <span className="mdetail-kpi-k">Notes</span>
                    <span className="mdetail-kpi-v tabular-nums">
                      {hubData.hubNotes.length}
                    </span>
                  </div>
                  <div className="mdetail-kpi">
                    <span className="mdetail-kpi-k">Links</span>
                    <span className="mdetail-kpi-v tabular-nums">
                      {activeConnections.length + hubData.externalLinks.length}
                    </span>
                  </div>
                  <div className="mdetail-kpi">
                    <span className="mdetail-kpi-k">Updated</span>
                    <span className="mdetail-kpi-v">
                      {formatShortDate(activeNode.updated_at)}
                    </span>
                  </div>
                </div>
              </div>

              {/* Filter inside topic */}
              <div className="mdetail-filter-bar">
                <Search size={13} className="mind-dim" />
                <input
                  type="text"
                  value={topicFilter}
                  onChange={(e) => setTopicFilter(e.target.value)}
                  placeholder={`Filter inside ${maskText(activeNode.label, privateMode)}…`}
                  className="mdetail-filter-input"
                />
                {topicFilter && (
                  <button
                    type="button"
                    className="mdetail-filter-clear"
                    onClick={() => setTopicFilter('')}
                    aria-label="Clear filter"
                  >
                    <X size={12} />
                  </button>
                )}
              </div>

              {/* Standing Rules & Preferences */}
              {hubData.rules.length > 0 && (
                <section className="mdetail-section">
                  <div className="mdetail-section-head">
                    <span>Standing rules & preferences</span>
                    <span className="tabular-nums mind-dim">
                      {hubData.rules.length}
                    </span>
                  </div>
                  <div className="mdetail-card-grid">
                    {hubData.rules.map((n) => {
                      const rec = n.ref_id ? memoryById.get(n.ref_id) : undefined;
                      const parsed = parseStructuredMemory(
                        rec ? memoryPrimaryText(rec) : n.preview
                      );
                      return (
                        <button
                          key={n.id}
                          type="button"
                          className="mdetail-item-card"
                          onClick={() => onJumpTo({ kind: 'node', nodeId: n.id })}
                        >
                          <div className="mdetail-item-top">
                            <span
                              className="mdetail-conn-dot"
                              style={{ backgroundColor: nodeAccentCss(n) }}
                            />
                            <span className="mdetail-item-kind">
                              {formatCategoryTitle(n.category)}
                            </span>
                            <ArrowUpRight size={12} className="mind-dim" />
                          </div>
                          <div className="mdetail-item-title">
                            {maskText(parsed.core, privateMode)}
                          </div>
                          {parsed.why && !privateMode && (
                            <div className="mdetail-item-why">
                              <span>WHY</span> {parsed.why}
                            </div>
                          )}
                        </button>
                      );
                    })}
                  </div>
                </section>
              )}

              {/* Notes & Dossiers */}
              {hubData.hubNotes.length > 0 && (
                <section className="mdetail-section">
                  <div className="mdetail-section-head">
                    <span>Notes & dossiers</span>
                    <span className="tabular-nums mind-dim">
                      {hubData.hubNotes.length}
                    </span>
                  </div>
                  <div className="mdetail-card-grid">
                    {hubData.hubNotes.map((n) => (
                      <button
                        key={n.id}
                        type="button"
                        className="mdetail-item-card"
                        onClick={() => onJumpTo({ kind: 'node', nodeId: n.id })}
                      >
                        <div className="mdetail-item-top">
                          <span
                            className="mdetail-conn-dot"
                            style={{ backgroundColor: nodeAccentCss(n) }}
                          />
                          <span className="mdetail-item-kind">Note</span>
                          <span className="mdetail-item-date">
                            {formatShortDate(n.updated_at)}
                          </span>
                          <ArrowUpRight size={12} className="mind-dim" />
                        </div>
                        <div className="mdetail-item-title">
                          {maskText(n.label, privateMode)}
                        </div>
                        <div className="mdetail-item-body">
                          {maskText(n.preview, privateMode)}
                        </div>
                      </button>
                    ))}
                  </div>
                </section>
              )}

              {/* Decisions & Facts */}
              {hubData.facts.length > 0 && (
                <section className="mdetail-section">
                  <div className="mdetail-section-head">
                    <span>Decisions & facts</span>
                    <span className="tabular-nums mind-dim">
                      {hubData.facts.length}
                    </span>
                  </div>
                  <div className="mdetail-card-grid">
                    {hubData.facts.map((n) => {
                      const rec = n.ref_id ? memoryById.get(n.ref_id) : undefined;
                      const parsed = parseStructuredMemory(
                        rec ? memoryPrimaryText(rec) : n.preview
                      );
                      return (
                        <button
                          key={n.id}
                          type="button"
                          className="mdetail-item-card"
                          onClick={() => onJumpTo({ kind: 'node', nodeId: n.id })}
                        >
                          <div className="mdetail-item-top">
                            <span
                              className="mdetail-conn-dot"
                              style={{ backgroundColor: nodeAccentCss(n) }}
                            />
                            <span className="mdetail-item-kind">
                              {formatCategoryTitle(n.category)}
                            </span>
                            <ArrowUpRight size={12} className="mind-dim" />
                          </div>
                          <div className="mdetail-item-title">
                            {maskText(parsed.core, privateMode)}
                          </div>
                          {parsed.why && !privateMode && (
                            <div className="mdetail-item-why">
                              <span>WHY</span> {parsed.why}
                            </div>
                          )}
                        </button>
                      );
                    })}
                  </div>
                </section>
              )}

              {/* Cross-Topic Linked Connections */}
              {hubData.externalLinks.length > 0 && (
                <section className="mdetail-section">
                  <div className="mdetail-section-head">
                    <span>Linked across topics</span>
                    <span className="tabular-nums mind-dim">
                      {hubData.externalLinks.length}
                    </span>
                  </div>
                  <div className="mdetail-conn-grid">
                    {hubData.externalLinks
                      .slice(0, 12)
                      .map(({ node, edge }) => renderConnectionCard(node, edge))}
                  </div>
                </section>
              )}
            </div>
          )}

          {/* ================================================================
              3. NOTE / DOSSIER SCREEN
              ================================================================ */}
          {activeNode && activeNode.kind === 'note' && (
            <div className="mdetail-view mdetail-split">
              <div className="mdetail-split-main">
                <div className="mdetail-hero">
                  {renderCornerFrame()}
                  <div className="mdetail-kicker">
                    <span
                      className="mdetail-glyph-dot"
                      style={{ borderColor: accent }}
                    >
                      <span style={{ backgroundColor: accent }} />
                    </span>
                    <span>
                      Note
                      {activeNode.meta.project
                        ? ` · ${maskText(activeNode.meta.project, privateMode)}`
                        : ''}
                    </span>
                  </div>
                  <h1 className="mdetail-title">
                    {maskText(activeNode.label, privateMode)}
                  </h1>
                  <div className="mdetail-hero-meta">
                    {activeNode.updated_at && (
                      <span className="mdetail-meta-pill">
                        <Clock size={11} />
                        {formatShortDate(activeNode.updated_at)}
                      </span>
                    )}
                    <span className="mdetail-meta-pill tabular-nums">
                      <GitBranch size={11} />
                      {activeConnections.length} links
                    </span>
                  </div>
                </div>

                <div className="mdetail-prose-card">
                  {loadingNote && !fullNote ? (
                    <div className="mind-dim">Loading note contents…</div>
                  ) : (
                    <div
                      className={`mdetail-markdown ${privateMode ? 'is-masked' : ''}`}
                    >
                      <MarkdownContent
                        content={
                          fullNote?.body || activeNode.preview || 'Empty note.'
                        }
                      />
                    </div>
                  )}
                </div>
              </div>

              <aside className="mdetail-split-rail">
                {activeNode.tags.length > 0 && !privateMode && (
                  <section className="mdetail-rail-block">
                    <div className="mdetail-section-head">
                      <span>Tags</span>
                    </div>
                    <div className="mind-tags">
                      {activeNode.tags.map((t) => (
                        <span key={t} className="mind-tag">
                          <Tag size={10} /> {t}
                        </span>
                      ))}
                    </div>
                  </section>
                )}

                <section className="mdetail-rail-block">
                  <div className="mdetail-section-head">
                    <span>Connected records</span>
                    <span className="tabular-nums mind-dim">
                      {activeConnections.length}
                    </span>
                  </div>
                  {activeConnections.length === 0 ? (
                    <div className="mind-dim" style={{ fontSize: 11.5 }}>
                      No direct connections.
                    </div>
                  ) : (
                    <div className="mdetail-conn-stack">
                      {activeConnections.map(({ node, edge }) =>
                        renderConnectionCard(node, edge)
                      )}
                    </div>
                  )}
                </section>
              </aside>
            </div>
          )}

          {/* ================================================================
              4. MEMORY CARD SCREEN
              ================================================================ */}
          {activeNode && activeNode.kind === 'memory' && parsedMemory && (
            <div className="mdetail-view mdetail-split">
              <div className="mdetail-split-main">
                <div className="mdetail-hero">
                  {renderCornerFrame()}
                  <div className="mdetail-kicker">
                    <span
                      className="mdetail-glyph-dot"
                      style={{ borderColor: accent }}
                    >
                      <span style={{ backgroundColor: accent }} />
                    </span>
                    <span>
                      {formatCategoryTitle(activeNode.category)}
                      {activeNode.meta.project
                        ? ` · ${maskText(activeNode.meta.project, privateMode)}`
                        : ''}
                    </span>
                  </div>
                  <h1 className="mdetail-title mdetail-title-fact">
                    {privateMode
                      ? 'Private mode is active. Content hidden for screen recording.'
                      : parsedMemory.core}
                  </h1>
                  <div className="mdetail-hero-meta">
                    {activeNode.updated_at && (
                      <span className="mdetail-meta-pill">
                        <Clock size={11} />
                        {formatShortDate(activeNode.updated_at)}
                      </span>
                    )}
                    <span className="mdetail-meta-pill tabular-nums">
                      <GitBranch size={11} />
                      {activeConnections.length} links
                    </span>
                    {activeNode.meta.confidence !== undefined &&
                      activeNode.meta.confidence !== null && (
                        <span className="mdetail-meta-pill tabular-nums">
                          {Math.round(activeNode.meta.confidence * 100)}%
                          confidence
                        </span>
                      )}
                  </div>
                </div>

                {/* Structured Rationale Callouts (Why / Instead of / Rule) */}
                {!privateMode &&
                  (parsedMemory.why ||
                    parsedMemory.insteadOf ||
                    parsedMemory.rule) && (
                    <div className="mdetail-rationale-stack">
                      {parsedMemory.why && (
                        <div className="mdetail-rationale-card is-why">
                          <div className="mdetail-rationale-label">
                            <Sparkles size={11} /> WHY
                          </div>
                          <p>{parsedMemory.why}</p>
                        </div>
                      )}
                      {parsedMemory.insteadOf && (
                        <div className="mdetail-rationale-card is-alt">
                          <div className="mdetail-rationale-label">
                            INSTEAD OF
                          </div>
                          <p>{parsedMemory.insteadOf}</p>
                        </div>
                      )}
                      {parsedMemory.rule && (
                        <div className="mdetail-rationale-card is-rule">
                          <div className="mdetail-rationale-label">RULE</div>
                          <p>{parsedMemory.rule}</p>
                        </div>
                      )}
                    </div>
                  )}

                {/* Record Metadata Grid */}
                <section className="mdetail-meta-grid">
                  {activeNode.meta.subject && (
                    <div className="mdetail-meta-cell">
                      <span className="mdetail-kpi-k">Subject</span>
                      <span className="mdetail-meta-val">
                        {maskText(activeNode.meta.subject, privateMode)}
                      </span>
                    </div>
                  )}
                  {activeNode.meta.predicate && (
                    <div className="mdetail-meta-cell">
                      <span className="mdetail-kpi-k">Predicate</span>
                      <span className="mdetail-meta-val">
                        {maskText(activeNode.meta.predicate, privateMode)}
                      </span>
                    </div>
                  )}
                  {activeNode.meta.path && (
                    <div className="mdetail-meta-cell is-wide">
                      <span className="mdetail-kpi-k">
                        <FolderOpen size={10} /> Path
                      </span>
                      <span className="mdetail-meta-val">
                        {maskText(activeNode.meta.path, privateMode)}
                      </span>
                    </div>
                  )}
                  {activeNode.meta.confidence !== undefined &&
                    activeNode.meta.confidence !== null && (
                      <div className="mdetail-meta-cell is-wide">
                        <span className="mdetail-kpi-k">Confidence</span>
                        <div className="mdetail-strength-track is-lg">
                          <div
                            className="mdetail-strength-fill"
                            style={{
                              width: `${Math.round(activeNode.meta.confidence * 100)}%`,
                              backgroundColor: accent,
                            }}
                          />
                        </div>
                      </div>
                    )}
                </section>
              </div>

              <aside className="mdetail-split-rail">
                {activeNode.tags.length > 0 && !privateMode && (
                  <section className="mdetail-rail-block">
                    <div className="mdetail-section-head">
                      <span>Tags</span>
                    </div>
                    <div className="mind-tags">
                      {activeNode.tags.map((t) => (
                        <span key={t} className="mind-tag">
                          #{t}
                        </span>
                      ))}
                    </div>
                  </section>
                )}

                <section className="mdetail-rail-block">
                  <div className="mdetail-section-head">
                    <span>Connected links</span>
                    <span className="tabular-nums mind-dim">
                      {activeConnections.length}
                    </span>
                  </div>
                  {activeConnections.length === 0 ? (
                    <div className="mind-dim" style={{ fontSize: 11.5 }}>
                      No direct connections.
                    </div>
                  ) : (
                    <div className="mdetail-conn-stack">
                      {activeConnections.map(({ node, edge }) =>
                        renderConnectionCard(node, edge)
                      )}
                    </div>
                  )}
                </section>
              </aside>
            </div>
          )}

          {/* ================================================================
              5. TAG / CONCEPT SCREEN
              ================================================================ */}
          {activeNode &&
            (activeNode.kind === 'tag' || activeNode.kind === 'concept') && (
              <div className="mdetail-view">
                <div className="mdetail-hero">
                  {renderCornerFrame()}
                  <div className="mdetail-kicker">
                    <Tag size={12} style={{ color: accent }} />
                    <span>{formatCategoryTitle(activeNode.category)}</span>
                  </div>
                  <h1 className="mdetail-title">
                    {maskText(activeNode.label, privateMode)}
                  </h1>
                  <p className="mdetail-lead">
                    {maskText(activeNode.preview, privateMode)}
                  </p>
                </div>

                <section className="mdetail-section">
                  <div className="mdetail-section-head">
                    <span>Linked memories, notes & hubs</span>
                    <span className="tabular-nums mind-dim">
                      {activeConnections.length}
                    </span>
                  </div>
                  <div className="mdetail-conn-grid">
                    {activeConnections.map(({ node, edge }) =>
                      renderConnectionCard(node, edge)
                    )}
                  </div>
                </section>
              </div>
            )}
        </div>
      </div>
    </div>
  );
};
