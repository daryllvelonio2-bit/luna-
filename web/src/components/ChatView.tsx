import React, { useState, useEffect, useRef, useMemo, useCallback } from 'react';
import type {
  AgentMode,
  ApprovalRequestPayload,
  ArtifactInfo,
  ClarifyRequestPayload,
  GoalStatus,
  JobSummary,
  PluginSummary,
  SkillSummary,
  SubagentProgressInfo,
  SudoRequestPayload,
  ToolCallItem,
  TranscriptMessageDto,
  WorkerProfile,
} from '../types';
import {
  ChevronDown,
  ChevronRight,
  ShieldAlert,
  HelpCircle,
  Terminal,
  FileText,
  Search,
  Wrench,
  Sparkles,
  Copy,
  Check,
  PanelLeft,
  Plus,
  GitBranch,
  Layers,
  MoreHorizontal,
  Minimize2,
  GitFork,
  Activity,
  AppWindow,
  Laptop,
  Pin,
  Image as ImageIcon,
  Maximize2,
  Keyboard,
  Volume2,
  Bookmark,
  Quote,
  ArrowDown,
  ArrowUp,
  Bot,
  ListChecks,
  Square,
  LoaderCircle,
  Pause,
  Play,
  MessageSquare,
  ChevronLeft,
  Timer,
  OctagonX,
  CircleCheck,
  X,
  Archive,
  PanelRight,
  ExternalLink,
} from 'lucide-react';
import { copyToClipboard } from './MarkdownContent';
import { StructuredAssistantContent } from './StructuredAssistantContent';
import { api } from '../api';
import { Composer } from './Composer';
import { SidePanel, type SidePanelDoc, type SidePanelTab } from './SidePanel';
import type { BrowserPendingAttachment } from './browser/types';
import type { ActiveDrawerTab } from './SessionDrawers';

type ContentWidthMode = 'focused' | 'balanced' | 'wide' | 'full';

interface ChatViewProps {
  sessionId: string | null;
  sessionTitle: string;
  workspaceRoot: string;
  provider: string;
  model: string;
  accountLabel?: string | null;
  /** Messages sent while a turn runs, shown instantly as pending bubbles. */
  pendingMessages?: Array<{
    id: string;
    text: string;
    mode: 'steer' | 'queue' | 'redirect';
    images?: string[];
  }>;
  onRemovePendingMessage?: (id: string) => void;
  mode: AgentMode;
  approvalsEnabled?: boolean;
  reasoningEffort: string | null;
  contextTokens: number;
  contextWindow: number;
  queuedCount: number;
  artifacts?: ArtifactInfo[];
  goal: GoalStatus | null;
  workers: Record<string, WorkerProfile>;
  skills: SkillSummary[];
  pluginCommands?: Array<{ pluginId: string; name: string; description: string }>;
  activePlugin?: PluginSummary | null;
  sidePanelOpen?: boolean;
  onToggleSidePanel?: () => void;
  sidePanelTab?: SidePanelTab;
  onSelectSidePanelTab?: (tab: SidePanelTab) => void;
  sidePanelWide?: boolean;
  onToggleSidePanelWide?: () => void;
  sidePanelWidth?: number | null;
  onResizeSidePanel?: (width: number) => void;
  sidePanelDocs?: SidePanelDoc[];
  activeSideDocId?: string | null;
  onOpenSideDoc?: (doc: SidePanelDoc) => void;
  onSelectSideDoc?: (id: string | null) => void;
  onCloseSideDoc?: (id: string) => void;
  onArtifactsChange?: (items: ArtifactInfo[]) => void;
  latestTodos?: TodoLine[];
  onGoalChange?: (goal: GoalStatus | null) => void;
  onError?: (msg: string) => void;
  onPluginUpdated?: (updated: PluginSummary) => void;
  onEditPluginWithLuna?: (plugin: PluginSummary) => void;
  onNotify?: (msg: string, kind?: 'info' | 'err') => void;
  theme?: 'dark' | 'light';
  composerPrefill?: string | null;
  onClearComposerPrefill?: () => void;
  notices: Array<{ id: string; text: string; kind: 'info' | 'err' }>;
  onDismissNotice: (id: string) => void;
  messages: TranscriptMessageDto[];
  transcriptLoading?: boolean;
  /** More stored history exists before the loaded page (server pagination). */
  hasEarlierTranscript?: boolean;
  loadingEarlier?: boolean;
  onLoadEarlier?: () => void;
  turnRunning: boolean;
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
  contentWidth?: ContentWidthMode;
  onCycleContentWidth?: () => void;
  onOpenCommandPalette?: () => void;
  zenMode?: boolean;
  onToggleZen?: () => void;
  onOpenShortcuts?: () => void;
  findOpen?: boolean;
  onToggleFind?: () => void;
  onOpenThinkingPicker: (anchorRect: DOMRect) => void;
  onOpenModelPicker: (anchorRect?: DOMRect) => void;
  onOpenWorkspacePicker: () => void;
  onOpenDrawer: (tab: ActiveDrawerTab) => void;
  onRenameSession: (name: string) => void;
  onSummarizeSession: () => void;
  onRememberSession: () => void;
  onForkSession: () => void;
  onNewSession: () => void;
  onSendMessage: (text: string, images?: string[], sendMode?: 'steer' | 'queue' | 'continue') => void;
  onSlashCommand: (raw: string, images?: string[]) => boolean;
  onInterrupt: () => void;
  onChangeMode: (mode: AgentMode) => void;
  onSetApprovals?: (enabled: boolean) => void;
  onChangeReasoning: (effort: string | null) => void;
  pendingApproval: ApprovalRequestPayload | null;
  onResolveApproval: (
    decision: 'run' | 'deny' | 'run_with_args' | 'deny_with_feedback',
    args?: unknown,
    feedback?: string
  ) => void;
  pendingClarify: ClarifyRequestPayload | null;
  onResolveClarify: (answers: Array<string | string[]>) => void;
  pendingSudo: SudoRequestPayload | null;
  onResolveSudo: (password: string | null) => void;
  onAskApprovalQuestion: (
    toolName: string | null,
    target: string | null,
    question: string
  ) => Promise<string>;
  pinnedSkills?: string[];
  onOpenSkillPin?: () => void;
  /** Live subagent activity by subagent id (`subagent_progress` events). */
  subagentProgress?: Record<string, SubagentProgressInfo>;
}

interface PairedToolStep {
  id: string;
  name: string;
  arguments: unknown;
  output?: string;
  hasOutput: boolean;
  isError?: boolean;
}

export interface BackgroundEvent {
  /** `subagent` or `job` — which harness completion this was. */
  source: 'subagent' | 'job';
  id: string;
  status: string;
  goal: string;
  result: string;
  elapsed?: string;
  raw: string;
}

type TaskRunStatus = 'running' | 'finished';

/** How often the transcript footer checks background shell job state. */
const TASK_STATUS_POLL_MS = 2500;

type ActivityEntry =
  | { kind: 'reasoning'; key: string; text: string }
  | { kind: 'tool'; step: PairedToolStep }
  | { kind: 'orphan'; key: string; output: string; isError?: boolean }
  | { kind: 'note'; key: string; text: string };

type RenderTurn =
  | { kind: 'user'; content: string; key: string; pendingId?: string; pendingMode?: 'steer' | 'queue' | 'redirect' }
  | {
      kind: 'background_event';
      events: BackgroundEvent[];
      key: string;
    }
  | {
      /** A compaction checkpoint: the summary the model kept, shown where the fold happened. */
      kind: 'compaction_summary';
      text: string;
      key: string;
    }
  | {
      kind: 'assistant';
      activities: ActivityEntry[];
      finalContents: string[];
      reasoningCount: number;
      toolCount: number;
      key: string;
      /** Summed provider usage over this turn's assistant messages (rounds). */
      usage?: { prompt: number; completion: number; cached: number; rounds: number };
    };

/** Path spellings the various providers use for the same target. */
const PATH_KEYS = ['path', 'filePath', 'filepath', 'file'] as const;

/** Make a path short enough to read at a glance: workspace-relative, then `~/…`, keeping the tail. */
function shortenPath(value: string, workspaceRoot?: string): string {
  let out = value;
  if (workspaceRoot && out.startsWith(workspaceRoot)) {
    out = out.slice(workspaceRoot.length).replace(/^\//, '') || '.';
  } else if (out.startsWith('/home/janelle/')) {
    out = `~/${out.slice('/home/janelle/'.length)}`;
  }
  if (out.length > 64) {
    out = `${out.slice(0, 24)}…${out.slice(-36)}`;
  }
  return out;
}

function truncateEnd(value: string, max: number): string {
  const flat = value.replace(/\s+/g, ' ').trim();
  return flat.length > max ? `${flat.slice(0, max - 1)}…` : flat;
}

/** Same token dialect as the TUI/REPL footers (exact below 10k, then k/M). */
function humanizeWebTokens(count: number): string {
  if (count >= 1_000_000) {
    const m = count / 1_000_000;
    return count % 1_000_000 === 0 ? `${count / 1_000_000}M` : `${Math.round(m * 10) / 10}M`;
  }
  if (count >= 10_000) {
    const k = count / 1_000;
    return k >= 100 || count % 1_000 === 0 ? `${Math.round(k)}k` : `${(Math.round(k * 10) / 10).toFixed(1).replace(/\.0$/, '')}k`;
  }
  return String(count);
}

/**
 * Dimmed stats line for a settled web turn. Tokens only — per-message
 * duration is not stored, so no tok/s or averages are fabricated here.
 * Returns null when the provider reported no usage for the turn.
 */
function formatWebTurnFooter(
  turn: Extract<RenderTurn, { kind: 'assistant' }>
): string | null {
  const u = turn.usage;
  if (!u || (u.prompt === 0 && u.completion === 0)) return null;
  const total = u.prompt + u.completion;
  const parts = [`${humanizeWebTokens(total)} tok`];
  if (u.prompt > 0 || u.completion > 0) {
    parts.push(`↑${humanizeWebTokens(u.prompt)} ↓${humanizeWebTokens(u.completion)}`);
  }
  if (u.cached > 0 && u.prompt > 0) {
    parts.push(`${Math.round((u.cached / u.prompt) * 100)}% cached`);
  }
  if (u.rounds > 0) parts.push(`${u.rounds} ${u.rounds === 1 ? 'round' : 'rounds'}`);
  if (turn.toolCount > 0) parts.push(`${turn.toolCount} ${turn.toolCount === 1 ? 'tool' : 'tools'}`);
  return parts.join(' · ');
}

interface PrimaryTarget {
  key: string;
  value: string;
  raw: unknown;
}

/** The one argument that says what this call acted on — the only thing the row shows. */
function primaryTarget(name: string, args: unknown, workspaceRoot?: string): PrimaryTarget | null {
  if (!args || typeof args !== 'object') return null;
  const obj = args as Record<string, unknown>;
  if (typeof obj.command === 'string' && obj.command.trim()) {
    return { key: 'command', value: truncateEnd(obj.command, 120), raw: obj.command };
  }
  for (const key of PATH_KEYS) {
    if (typeof obj[key] === 'string' && obj[key]) {
      return { key, value: shortenPath(obj[key], workspaceRoot), raw: obj[key] };
    }
  }
  for (const key of ['pattern', 'query', 'url', 'goal'] as const) {
    if (typeof obj[key] === 'string' && obj[key]) {
      return { key, value: truncateEnd(obj[key], 120), raw: obj[key] };
    }
  }
  if (name === 'list_files' && typeof obj.depth === 'number') {
    return { key: 'depth', value: `depth ${obj.depth}`, raw: obj.depth };
  }
  const firstKey = Object.keys(obj).find((k) => typeof obj[k] === 'string' && obj[k] !== '');
  return firstKey
    ? { key: firstKey, value: truncateEnd(obj[firstKey] as string, 120), raw: obj[firstKey] }
    : null;
}

/**
 * Parameters worth showing in the drawer: everything except the primary target the row
 * already shows (and its path aliases repeating it). A long/multi-line shell command is
 * kept whole, since the row only shows its first line.
 */
function extraParams(
  primary: PrimaryTarget | null,
  args: unknown,
  workspaceRoot?: string
): Array<{ key: string; value: string; raw: string }> {
  if (!args || typeof args !== 'object') return [];
  const obj = args as Record<string, unknown>;
  const rows: Array<{ key: string; value: string; raw: string }> = [];
  for (const [key, value] of Object.entries(obj)) {
    if (value === undefined || value === null || value === '' || value === false) continue;
    if (Array.isArray(value) && value.length === 0) continue;
    const isPathAlias = (PATH_KEYS as readonly string[]).includes(key);
    if (isPathAlias && primary && value === primary.raw) continue;
    if (!isPathAlias && primary?.key === key) {
      const rawText = typeof value === 'string' ? value : '';
      const longCommand = key === 'command' && (rawText.includes('\n') || rawText.length > 120);
      if (!longCommand) continue;
    }
    let display: string;
    if (typeof value === 'string') {
      display =
        isPathAlias || key === 'workdir' || key === 'cwd'
          ? shortenPath(value, workspaceRoot)
          : truncateEnd(value, 120);
    } else if (Array.isArray(value)) {
      const parts = value.map((v) => truncateEnd(String(v), 40));
      display = parts.slice(0, 3).join(', ') + (parts.length > 3 ? `, +${parts.length - 3} more` : '');
    } else if (typeof value === 'object') {
      display = truncateEnd(JSON.stringify(value), 120);
    } else {
      display = String(value);
    }
    rows.push({ key, value: display, raw: typeof value === 'string' ? value : display });
  }
  return rows;
}

/** First non-empty line of an output — the actionable part of an error. */
function firstOutputLine(output?: string): string {
  if (!output) return '';
  const line = output.split('\n').find((l) => l.trim().length > 0);
  return line ? truncateEnd(line, 120) : '';
}

interface OutputPreview {
  summary?: string;
  lines: string[];
  total: number;
}

/**
 * Reduce a tool result to what is worth reading: drop the harness header line that merely
 * repeats the target (`Read file …, lines 1-92`), keep a count for listings, and cap the
 * preview. Errors keep only their first lines — that is where the reason lives.
 */
function previewOutput(output: string, isError?: boolean): OutputPreview {
  const all = output.split('\n');
  let body = all;
  let summary: string | undefined;
  const first = all[0] ?? '';
  const dirMatch = first.match(/^Read directory .*entries \d+-\d+/);
  if (dirMatch) {
    body = all.slice(1);
    summary = `${body.filter((l) => l.trim()).length} entries`;
  } else if (/^Read file .*lines \d+-\d+/.test(first) || /^Read directory /.test(first)) {
    body = all.slice(1);
  }
  if (isError) {
    const meaningful = body.filter((l) => l.trim().length > 0).slice(0, 3);
    return { lines: meaningful, total: meaningful.length };
  }
  return { summary, lines: body.slice(0, 10), total: body.length };
}

export interface TodoLine { id: string; status: string; text: string; }

/** Parse a `todo_list` result (`[id] status text` lines, core render) into rows. */
export function parseTodoLines(output: string): TodoLine[] {
  const rows: TodoLine[] = [];
  for (const raw of output.split('\n')) {
    const m = raw.match(/^\[(\d+)\]\s+(pending|in_progress|done)\s+(.*)$/);
    if (m) rows.push({ id: m[1], status: m[2], text: m[3] });
  }
  return rows;
}

function todoGlyph(status: string): React.ReactNode {
  if (status === 'done') return <Check size={12} strokeWidth={3} />;
  if (status === 'in_progress') return <LoaderCircle size={12} className="todo-spin" />;
  return <Square size={11} />;
}

const StatusPill: React.FC<{ status: string }> = ({ status }) => {
  const st = status.trim().toLowerCase();
  const cls = st.startsWith('completed') || st === 'done' || st.startsWith('finished')
    ? 'is-completed'
    : st.startsWith('failed') || st.startsWith('error')
      ? 'is-failed'
      : st.startsWith('paused')
        ? 'is-paused'
        : st.startsWith('running') || st.startsWith('in_progress')
          ? 'is-running'
          : 'is-other';
  const label = st.startsWith('completed') ? 'Completed'
    : st.startsWith('failed') ? 'Failed'
    : st.startsWith('paused') ? 'Paused'
    : st.startsWith('running') ? 'Running'
    : st.startsWith('in_progress') ? 'In progress'
    : st.startsWith('pending') ? 'Pending'
    : st.startsWith('done') ? 'Done'
    : status;
  return <span className={`status-pill ${cls}`}>{label}</span>;
};

type TodoFilter = 'all' | 'pending' | 'active' | 'done';

/**
 * Proper todo card: header (title, X/Y, progress bar), filter chips with counts,
 * rows with real checkbox visuals (Lucide icons, never raw glyph text).
 * Collapsed summary mode when >10 items: progress + current + next only.
 */
export const TodoListCard: React.FC<{ rows: TodoLine[]; compact?: boolean }> = ({ rows, compact = false }) => {
  const [expanded, setExpanded] = useState(false);
  const [filter, setFilter] = useState<TodoFilter>('all');
  if (rows.length === 0) {
    return <div className="tool-result-empty">No tasks tracked in this session yet.</div>;
  }
  const done = rows.filter((r) => r.status === 'done').length;
  const pct = Math.round((done / rows.length) * 100);
  const current = rows.find((r) => r.status === 'in_progress');
  const nextPending = rows.find((r) => r.status === 'pending');
  const collapsed = !expanded && (compact || rows.length > 10);
  const counts: Record<TodoFilter, number> = {
    all: rows.length,
    pending: rows.filter((r) => r.status === 'pending').length,
    active: rows.filter((r) => r.status === 'in_progress').length,
    done: rows.filter((r) => r.status === 'done').length,
  };
  const visible = collapsed
    ? [current, nextPending].filter((r): r is TodoLine => Boolean(r))
    : filter === 'all'
      ? rows
      : rows.filter((r) => filter === 'done' ? r.status === 'done' : filter === 'active' ? r.status === 'in_progress' : r.status === 'pending');
  return (
    <div className="todo-list-card">
      <div className="todo-list-head">
        <span className="todo-list-title"><ListChecks size={13} /> Todos</span>
        <span className="todo-list-count tabular-nums">{done}/{rows.length} done</span>
        <span className="todo-list-pct tabular-nums">{pct}%</span>
      </div>
      <div className="todo-progress" role="progressbar" aria-valuenow={pct} aria-valuemin={0} aria-valuemax={100} aria-label={`${done} of ${rows.length} done`}>
        <div className="todo-progress-fill" style={{ width: `${pct}%` }} />
      </div>
      {!collapsed && rows.length > 1 && (
        <div className="todo-filters" role="group" aria-label="Filter todos">
          {(['all', 'pending', 'active', 'done'] as TodoFilter[]).map((f) => (
            <button key={f} type="button" className={`todo-chip ${filter === f ? 'active' : ''}`} onClick={() => setFilter(f)} aria-pressed={filter === f}>
              {f === 'all' ? 'All' : f}: <span className="tabular-nums">{counts[f]}</span>
            </button>
          ))}
        </div>
      )}
      <div className="todo-list-rows">
        {visible.map((r) => (
          <div key={r.id} className={`todo-list-row is-${r.status}`} title={r.text}>
            <span className={`todo-box is-${r.status}`} aria-hidden="true">{todoGlyph(r.status)}</span>
            <span className="todo-list-id">#{r.id}</span>
            <span className="todo-list-text" title={r.text}>{r.text}</span>
            <span className="todo-status-pill"><StatusPill status={r.status} /></span>
          </div>
        ))}
        {visible.length === 0 && <div className="tool-result-empty">No {filter} items.</div>}
      </div>
      {(compact || rows.length > 10) && (
        <button type="button" className="todo-expand-btn" onClick={() => setExpanded((v) => !v)} aria-expanded={expanded}>
          {expanded ? 'Show less' : `Show all ${rows.length} tasks`}
        </button>
      )}
    </div>
  );
};

const TodoResultPreview: React.FC<{ output: string }> = ({ output }) => {
  // One muted delta line, never a checklist card: the full list lives in the
  // persistent Tasks drawer. Legacy outputs (first line = confirmation,
  // rest = old full render) collapse to that first line.
  const lines = (output || '').split('\n').filter((l) => l.trim());
  if (lines.length === 0) {
    return <div className="tool-result-empty">No tasks tracked in this session yet.</div>;
  }
  return <div className="todo-delta-line" title={lines[0]}>{lines[0].trim()}</div>;
};

/** Line diff of patch old/new strings — common prefix trimmed, +/- rows. */
function diffPatchLines(oldStr: string, newStr: string): Array<{ kind: 'add' | 'del' | 'ctx'; text: string }> {
  const a = oldStr.split('\n');
  const b = newStr.split('\n');
  let p = 0;
  while (p < a.length && p < b.length && a[p] === b[p]) p++;
  let s = 0;
  while (s < a.length - p && s < b.length - p && a[a.length - 1 - s] === b[b.length - 1 - s]) s++;
  const rows: Array<{ kind: 'add' | 'del' | 'ctx'; text: string }> = [];
  const MAX_CTX = 60;
  const pStart = Math.max(0, p - MAX_CTX);
  const sEnd = Math.min(a.length, a.length - s + MAX_CTX);
  for (let i = pStart; i < p; i++) rows.push({ kind: 'ctx', text: a[i] });
  for (let i = p; i < a.length - s; i++) rows.push({ kind: 'del', text: a[i] });
  for (let i = p; i < b.length - s; i++) rows.push({ kind: 'add', text: b[i] });
  for (let i = a.length - s; i < sEnd; i++) rows.push({ kind: 'ctx', text: a[i] });
  if (rows.length === 0) rows.push({ kind: 'ctx', text: '(no line changes)' });
  return rows;
}

type PatchEditPreview = { oldStr: string; newStr: string };

/**
 * Patch preview: the actual change first (~70% of the block), metadata as a
 * single compact header row (~30%), after the diff. No tall header stack.
 */
const PatchPreview: React.FC<{
  path: string;
  oldStr: string;
  newStr: string;
  edits?: PatchEditPreview[];
  output: string;
  isError?: boolean;
}> = ({
  path,
  oldStr,
  newStr,
  edits,
  output,
  isError,
}) => {
  const [copied, setCopied] = useState(false);
  const hunks = edits && edits.length > 0 ? edits : [{ oldStr, newStr }];
  const rows = hunks.flatMap((hunk, index) => {
    const hunkRows = diffPatchLines(hunk.oldStr, hunk.newStr);
    return index === 0
      ? hunkRows
      : [{ kind: 'ctx' as const, text: `── edit ${index + 1} ──` }, ...hunkRows];
  });
  const adds = rows.filter((r) => r.kind === 'add').length;
  const dels = rows.filter((r) => r.kind === 'del').length;
  const visible = rows.slice(0, 80);
  return (
    <div className={`patch-preview ${isError ? 'is-error' : ''}`}>
      <div className="patch-diff" role="table" aria-label={`Patch diff for ${path}`}>
        {visible.map((r, i) => (
          <div key={i} className={`diff-row is-${r.kind}`} role="row">
            <span className="diff-sign" aria-hidden="true">{r.kind === 'add' ? '+' : r.kind === 'del' ? '−' : ''}</span>
            <span className="diff-code">{r.text || ' '}</span>
          </div>
        ))}
        {rows.length > visible.length && (
          <div className="diff-row is-ctx" role="row">
            <span className="diff-sign" aria-hidden="true">⋮</span>
            <span className="diff-code">+{rows.length - visible.length} more lines</span>
          </div>
        )}
      </div>
      <div className="patch-meta">
        <span className="patch-path" title={path}>{path}</span>
        <span className="patch-stat" aria-label={`${adds} additions, ${dels} deletions`}>
          <span className="patch-add">+{adds}</span>
          <span className="patch-del">−{dels}</span>
        </span>
        {isError && <span className="patch-error" title={output}>{firstOutputLine(output) || 'Error'}</span>}
        <button
          type="button"
          className="turn-action-btn patch-copy"
          onClick={() => {
            copyToClipboard(output)
              .then(() => { setCopied(true); setTimeout(() => setCopied(false), 1800); })
              .catch(() => {});
          }}
        >
          {copied ? <Check size={12} /> : <Copy size={12} />}
          <span>{copied ? 'Copied' : 'Copy'}</span>
        </button>
      </div>
    </div>
  );
};

/**
 * Result preview with a bounded "show all" (first 200 lines) and a copy action.
 * The full text is one click away via Copy — it is not dumped into the transcript.
 */
const ToolResultPreview: React.FC<{ output: string; isError?: boolean; toolName?: string }> = ({
  output,
  isError,
  toolName,
}) => {
  const [showAll, setShowAll] = useState(false);
  const [copied, setCopied] = useState(false);
  if (toolName === 'todo_list' && !isError) {
    return <TodoResultPreview output={output} />;
  }
  if (!output.trim()) {
    return <div className="tool-result-empty">No output</div>;
  }
  const preview = previewOutput(output, isError);
  const shownLines = showAll
    ? output.split('\n').slice(0, 200)
    : preview.lines.map((l) => (l.length > 240 ? `${l.slice(0, 240)}…` : l));
  const totalLines = output.split('\n').length;
  const hiddenCount = totalLines - shownLines.length;
  return (
    <div className={`tool-result ${isError ? 'tool-result-error' : ''}`}>
      {preview.summary && <div className="tool-result-summary">{preview.summary}</div>}
      <pre className="tool-result-pre">{shownLines.join('\n')}</pre>
      <div className="tool-result-actions">
        {!isError && hiddenCount > 0 && (
          <button
            type="button"
            className="turn-action-btn"
            onClick={() => setShowAll((v) => !v)}
          >
            {showAll ? 'Show less' : `Show all ${totalLines} lines`}
          </button>
        )}
        <button
          type="button"
          className="turn-action-btn"
          onClick={() => {
            copyToClipboard(output)
              .then(() => {
                setCopied(true);
                setTimeout(() => setCopied(false), 1800);
              })
              .catch(() => {});
          }}
        >
          {copied ? <Check size={12} /> : <Copy size={12} />}
          <span>{copied ? 'Copied' : 'Copy'}</span>
        </button>
        {showAll && hiddenCount > 0 && (
          <span className="tool-result-note">+{hiddenCount} more — use Copy for the full text</span>
        )}
      </div>
    </div>
  );
};

/** Canonical TUI subagent card header (`subagents.rs format_subagent_card_header`):
 *  `Subagent [agent]: goal (+N more)` with the diamond lead. Returns null for
 *  non-subagent tools and for pure control actions (list/poll/wait). */
function subagentCardHeader(
  name: string,
  args: unknown
): { label: string; agent: string; goal: string; count: number } | null {
  if (name !== 'subagent' && name !== 'delegate_task') return null;
  if (!args || typeof args !== 'object') return null;
  const obj = args as Record<string, unknown>;
  const str = (v: unknown) => (typeof v === 'string' && v.trim() ? v.trim() : null);
  const tasks = Array.isArray(obj.tasks) ? (obj.tasks as Array<Record<string, unknown>>) : null;
  const action = str(obj.action);
  if (action && ['list', 'poll', 'wait'].includes(action) && !tasks) return null;
  const first = tasks?.[0];
  const agent =
    str(obj.agent) ?? str(obj.subagent_type) ?? str(obj.worker) ??
    (first ? (str(first.agent) ?? str(first.worker) ?? str(first.role)) : null) ??
    'general';
  const rawDesc =
    (first ? (str(first.title) ?? str(first.description) ?? str(first.goal)) : null) ??
    str(obj.description) ?? str(obj.title) ?? str(obj.goal);
  const desc = rawDesc ? rawDesc : null;
  const count = tasks ? tasks.length : 1;
  const extra = count > 1 ? ` (+${count - 1} more)` : '';
  if (desc) return { label: `Subagent [${agent}]: ${truncateEnd(desc, 76)}${extra}`, agent, goal: rawDesc ?? desc, count };
  if (action === 'spawn' || name === 'subagent') return { label: `Subagent [${agent}]`, agent, goal: '', count };
  return null;
}

function subagentStatusFromStep(tc: PairedToolStep, progress?: SubagentProgressInfo): { status: string; activity?: string; tools?: string } {
  const live = progress?.activity?.trim();
  if (tc.isError) return { status: 'failed', activity: firstOutputLine(tc.output) || live };
  if (!tc.hasOutput) return { status: 'running', activity: live };
  const out = (tc.output ?? '').toLowerCase();
  if (out.includes('paused')) return { status: 'paused', activity: live };
  if (out.includes('failed') || out.includes('error')) return { status: 'failed', activity: live };
  return { status: 'completed', activity: live };
}

function argsString(args: unknown, ...keys: string[]): string | null {
  if (!args || typeof args !== 'object') return null;
  const obj = args as Record<string, unknown>;
  for (const k of keys) {
    const v = obj[k];
    if (typeof v === 'string' && v.trim()) return v.trim();
  }
  return null;
}

function tasksArray(args: unknown): Array<Record<string, unknown>> | null {
  if (!args || typeof args !== 'object') return null;
  const t = (args as Record<string, unknown>).tasks;
  return Array.isArray(t) ? (t as Array<Record<string, unknown>>) : null;
}

function firstString(rec: Record<string, unknown> | null | undefined, ...keys: string[]): string | null {
  if (!rec) return null;
  for (const k of keys) {
    const v = rec[k];
    if (typeof v === 'string' && v.trim()) return v.trim();
  }
  return null;
}

function rawFirstString(rec: Record<string, unknown>, ...keys: string[]): string | null {
  for (const k of keys) {
    const v = rec[k];
    if (typeof v === 'string') return v;
  }
  return null;
}

function patchEditsFromArgs(name: string, args: unknown): PatchEditPreview[] {
  if (!args || typeof args !== 'object') return [];
  const obj = args as Record<string, unknown>;
  if (name.toLowerCase() === 'multi_patch') {
    const rawList = Array.isArray(obj.edits)
      ? obj.edits
      : Array.isArray(obj.patches)
        ? obj.patches
        : [];
    return rawList.flatMap((item) => {
      if (!item || typeof item !== 'object') return [];
      const rec = item as Record<string, unknown>;
      const oldStr = rawFirstString(rec, 'old_string', 'oldString', 'oldText', 'Target', 'target') ?? '';
      const newStr = rawFirstString(rec, 'new_string', 'newString', 'newText', 'Replacement', 'replacement') ?? '';
      return oldStr || newStr ? [{ oldStr, newStr }] : [];
    });
  }
  const oldStr = rawFirstString(obj, 'old_string', 'oldString', 'oldText', 'Target', 'target') ?? '';
  const newStr = rawFirstString(obj, 'new_string', 'newString', 'newText', 'Replacement', 'replacement') ?? '';
  return oldStr || newStr ? [{ oldStr, newStr }] : [];
}

function getToolIcon(name: string) {
  if (name === 'todo_list') {
    return <ListChecks size={13} />;
  }
  const lower = name.toLowerCase();
  if (lower === 'subagent' || lower === 'delegate_task') {
    return <Bot size={13} />;
  }
  if (lower.includes('terminal') || lower.includes('shell') || lower.includes('exec')) {
    return <Terminal size={13} />;
  }
  if (lower.includes('read') || lower.includes('write') || lower.includes('patch') || lower.includes('file')) {
    return <FileText size={13} />;
  }
  if (lower.includes('search') || lower.includes('find') || lower.includes('list')) {
    return <Search size={13} />;
  }
  return <Wrench size={13} />;
}

/**
 * Defensive parser for stored background-completion system messages.
 * Subagent: `[background subagent finished]\nSubagent {id} {status}: {goal}\n\nResult:\n{body}`
 * Job: `[background job finished]\nBackground job(s) finished:\n{notice lines}...`
 * Returns null for anything else. Lowest-conflict choice: inline here in
 * ChatView (StructuredAssistantContent only handles inline job blocks inside
 * assistant prose; these are standalone system messages that never reach it).
 */
function parseBackgroundEvent(raw: string): BackgroundEvent | null {
  const text = raw.trim();
  const sub = /^\[background subagent finished\]\s*\n?([\s\S]*)$/i.exec(text);
  if (sub) {
    const rest = sub[1];
    const head = /Subagent\s+(\S+)\s+([^:\n]+):\s*([\s\S]*?)(?:\n\s*\nResult:\s*\n?|\nResult:\s*\n?|$)/i.exec(rest);
    let id = 'subagent';
    let status = 'completed';
    let goal = '';
    let result = '';
    if (head) {
      id = head[1];
      status = head[2].trim();
      goal = head[3].trim();
      const after = rest.slice(head.index + head[0].length);
      result = after.trim();
      if (!result && /(?:^|\n)Result:\s*\n?([\s\S]*)$/i.test(rest)) {
        result = (/(?:^|\n)Result:\s*\n?([\s\S]*)$/i.exec(rest)?.[1] ?? '').trim();
      }
    } else {
      result = rest.trim();
    }
    return { source: 'subagent', id, status, goal, result, raw: text };
  }
  const job = /^\[background job finished\]\s*\n?([\s\S]*)$/i.exec(text);
  if (job) {
    const rest = job[1];
    const lines = rest.split('\n').map((l) => l.trim()).filter(Boolean);
    const firstLine = lines[0] ?? '';
    const idMatch = /Background job\s+(\S+)\s+stopped:\s*(.+)$/i.exec(firstLine)
      ?? /Background job\s+(\S+)/i.exec(firstLine);
    const ids = firstLine.match(/finished:\s*(.+)$/i)?.[1]?.trim();
    const id = idMatch ? idMatch[1] : (ids ?? 'job');
    const status = /exit\s+(-?\d+)/i.test(rest) ? 'completed' : (/failed/i.test(rest) ? 'failed' : 'completed');
    const dur = /duration:\s*(.+)$/im.exec(rest)?.[1]?.trim();
    const tail = /Output tail:\s*\n([\s\S]*)$/i.exec(rest)?.[1]?.trim()
      ?? lines.slice(1).join('\n');
    return { source: 'job', id, status, goal: firstLine || 'Background job', result: tail, elapsed: dur, raw: text };
  }
  return null;
}

function isBackgroundEventText(raw: string): boolean {
  const t = raw.trimStart();
  return t.startsWith('[background subagent finished]') || t.startsWith('[background job finished]');
}

function formatShortDuration(secs: number): string {
  const s = Math.max(0, Math.round(secs));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  const rem = s % 60;
  if (m >= 60) {
    const h = Math.floor(m / 60);
    return `${h}h ${m % 60}m`;
  }
  return rem === 0 || m >= 5 ? `${m}m` : `${m}m ${rem}s`;
}

function baseName(path: string): string {
  const clean = path.replace(/\\/g, '/').replace(/\/+$/, '');
  const parts = clean.split('/');
  return parts[parts.length - 1] || path;
}

function fileExtMeta(path: string): { glyph: string; cls: string } {
  const name = baseName(path).toLowerCase();
  const dot = name.lastIndexOf('.');
  const ext = dot >= 0 ? name.slice(dot + 1) : '';
  switch (ext) {
    case 'rs': return { glyph: '⚙', cls: 'ext-rs' };
    case 'ts': return { glyph: 'TS', cls: 'ext-ts' };
    case 'tsx':
    case 'jsx': return { glyph: '⚛', cls: 'ext-tsx' };
    case 'js':
    case 'mjs':
    case 'cjs': return { glyph: 'JS', cls: 'ext-js' };
    case 'css':
    case 'scss': return { glyph: '#', cls: 'ext-css' };
    case 'json': return { glyph: '{}', cls: 'ext-json' };
    case 'md':
    case 'mdx': return { glyph: 'MD', cls: 'ext-md' };
    case 'html':
    case 'htm': return { glyph: '<>', cls: 'ext-html' };
    case 'py': return { glyph: 'PY', cls: 'ext-py' };
    case 'yaml':
    case 'yml':
    case 'toml': return { glyph: 'Y', cls: 'ext-yaml' };
    case 'sh':
    case 'ps1':
    case 'cmd': return { glyph: '$_', cls: 'ext-sh' };
    case 'go': return { glyph: 'GO', cls: 'ext-go' };
    default: return { glyph: '•', cls: 'ext-other' };
  }
}

const FileBadge: React.FC<{ path: string }> = ({ path }) => {
  const meta = fileExtMeta(path);
  return (
    <span className={`ag-file-badge ${meta.cls}`} aria-hidden="true">
      {meta.glyph}
    </span>
  );
};

function isEditTool(name: string): boolean {
  const n = name.toLowerCase();
  return n === 'patch' || n === 'replace_string' || n === 'multi_patch' || n === 'write_file' || n === 'edit_file';
}

function countLines(text: string): number {
  if (!text) return 0;
  return text.split('\n').length;
}

function computeEditStats(name: string, args: unknown): { added: number; removed: number } | null {
  if (!args || typeof args !== 'object') return null;
  const obj = args as Record<string, unknown>;
  const n = name.toLowerCase();
  if (n === 'patch' || n === 'replace_string' || n === 'edit_file') {
    const oldStr = argsString(args, 'old_string', 'oldString', 'oldText', 'Target', 'target') ?? '';
    const newStr = argsString(args, 'new_string', 'newString', 'newText', 'Replacement', 'replacement') ?? '';
    if (!oldStr && !newStr) return null;
    const rows = diffPatchLines(oldStr, newStr);
    return {
      added: rows.filter((r) => r.kind === 'add').length,
      removed: rows.filter((r) => r.kind === 'del').length,
    };
  }
  if (n === 'multi_patch' && Array.isArray(obj.edits || obj.patches)) {
    const list = (obj.edits || obj.patches) as Array<Record<string, unknown>>;
    let added = 0;
    let removed = 0;
    for (const item of list) {
      const oldStr = firstString(item, 'old_string', 'oldString', 'oldText', 'Target', 'target') ?? '';
      const newStr = firstString(item, 'new_string', 'newString', 'newText', 'Replacement', 'replacement') ?? '';
      const rows = diffPatchLines(oldStr, newStr);
      added += rows.filter((r) => r.kind === 'add').length;
      removed += rows.filter((r) => r.kind === 'del').length;
    }
    return { added, removed };
  }
  if (n === 'write_file') {
    const content = typeof obj.content === 'string' ? obj.content : typeof obj.Content === 'string' ? obj.Content : '';
    return content ? { added: countLines(content), removed: 0 } : null;
  }
  return null;
}

function summarizeCommandLabel(raw: string): string {
  const flat = raw.replace(/\s+/g, ' ').trim();
  const stripped = flat
    .replace(/^Set-Location\s+[^;]+;\s*/i, '')
    .replace(/^cd\s+[^;&]+(?:&&|;)\s*/i, '')
    .trim();
  const candidate = stripped || flat;
  if (candidate.length <= 54) return candidate;
  const firstSeg = candidate.split(/[;|]|&&/)[0]?.trim() || candidate;
  return truncateEnd(firstSeg, 54);
}

function summarizeTurnActions(activities: ActivityEntry[]): string {
  let hasCmd = false;
  let hasEdit = false;
  let hasRead = false;
  let hasSearch = false;
  let hasBrowser = false;
  let hasSubagent = false;
  for (const act of activities) {
    if (act.kind !== 'tool') continue;
    const n = act.step.name.toLowerCase();
    if (n === 'terminal' || n.includes('shell') || n.includes('exec')) hasCmd = true;
    else if (isEditTool(n)) hasEdit = true;
    else if (n === 'read_file' || n === 'view_image' || n === 'list_files') hasRead = true;
    else if (n.includes('search') || n.includes('grep') || n.includes('find')) hasSearch = true;
    else if (n === 'browser') hasBrowser = true;
    else if (n === 'subagent' || n === 'delegate_task') hasSubagent = true;
  }
  const parts: string[] = [];
  if (hasCmd) parts.push('ran commands');
  if (hasEdit) parts.push('edited files');
  if (hasBrowser) parts.push('used browser');
  if (hasSubagent) parts.push('ran subagents');
  if (hasSearch && !hasEdit) parts.push('searched code');
  if (hasRead && parts.length < 2) parts.push('read files');
  if (parts.length === 0) return 'Working steps';
  const sentence = parts.slice(0, 3).join(', ');
  return sentence.charAt(0).toUpperCase() + sentence.slice(1);
}

function toolLabel(name: string): string {
  const n = name.toLowerCase();
  if (n === 'terminal' || n.includes('shell') || n.includes('exec')) return 'Terminal';
  if (n.includes('read') || n.includes('write') || n.includes('patch') || n.includes('file')) return 'Files';
  if (n.includes('search') || n.includes('find') || n.includes('list')) return 'Search';
  if (n === 'subagent' || n === 'delegate_task') return 'Subagents';
  if (n === 'todo_list') return 'Todos';
  return name;
}

function buildRenderTurns(messages: TranscriptMessageDto[], pendingMessages: ChatViewProps['pendingMessages'] = []): RenderTurn[] {
  const turns: RenderTurn[] = [];
  let currentAssistant: Extract<RenderTurn, { kind: 'assistant' }> | null = null;
  const toolStepById = new Map<string, PairedToolStep>();

  const flushAssistant = () => {
    if (!currentAssistant) return;
    turns.push(currentAssistant);
    currentAssistant = null;
  };

  messages.forEach((m, idx) => {
    const contentText = typeof m.content === 'string' ? m.content : '';
    // Compaction checkpoint: never a turn. Flush the open assistant turn and
    // stand the summary where the fold happened; it carries no actions/footer.
    if (m.is_summary) {
      flushAssistant();
      turns.push({
        kind: 'compaction_summary',
        text: contentText.trim(),
        key: `s-${m.seq ?? idx}`,
      });
      return;
    }
    const isBgEvent = isBackgroundEventText(contentText)
      && (m.role === 'system' || m.role === 'user');
    if (isBgEvent) {
      flushAssistant();
      const parsed = parseBackgroundEvent(contentText);
      const ev: BackgroundEvent = parsed ?? {
        source: contentText.trimStart().startsWith('[background subagent') ? 'subagent' : 'job',
        id: 'background',
        status: 'completed',
        goal: '',
        result: contentText.trim(),
        raw: contentText,
      };
      // Background shell job completions live in the Tasks panel now; keep the
      // transcript row only for subagent completions.
      if (ev.source === 'job') return;
      const last = turns[turns.length - 1];
      if (last?.kind === 'background_event') {
        last.events.push(ev);
      } else {
        turns.push({ kind: 'background_event', events: [ev], key: `bg-${idx}` });
      }
      return;
    }

    if (m.role === 'user') {
      const trimmedUser = (m.content || '').trim();
      if (
        trimmedUser === '[image read by view_image]' ||
        trimmedUser.startsWith('[image read by view_image]\n')
      ) {
        return;
      }
      flushAssistant();
      turns.push({
        kind: 'user',
        content: m.content || '',
        key: `u-${idx}`,
      });
      return;
    }

    if (m.role === 'tool') {
      const output = m.content || '';
      if (m.tool_call_id && toolStepById.has(m.tool_call_id)) {
        const step = toolStepById.get(m.tool_call_id)!;
        step.output = output;
        step.hasOutput = true;
        step.isError = Boolean(m.is_error);
      } else {
        if (!currentAssistant) {
          currentAssistant = {
            kind: 'assistant',
            activities: [],
            finalContents: [],
            reasoningCount: 0,
            toolCount: 0,
            key: `a-${idx}`,
          };
        }
        currentAssistant.activities.push({
          kind: 'orphan',
          key: `orphan-${idx}`,
          output,
          isError: Boolean(m.is_error),
        });
        currentAssistant.toolCount += 1;
      }
      return;
    }

    if (!currentAssistant) {
      currentAssistant = {
        kind: 'assistant',
        activities: [],
        finalContents: [],
        reasoningCount: 0,
        toolCount: 0,
        key: `a-${idx}`,
      };
    }

    const hasReasoning = Boolean(m.reasoning && m.reasoning.trim().length > 0);
    if (hasReasoning && m.reasoning) {
      currentAssistant.activities.push({
        kind: 'reasoning',
        key: `r-${idx}`,
        text: m.reasoning,
      });
      currentAssistant.reasoningCount += 1;
    }

    const rawTools = m.tool_calls || [];
    rawTools.forEach((tc: ToolCallItem, tIdx: number) => {
      const step: PairedToolStep = {
        id: tc.id || `tc-${idx}-${tIdx}`,
        name: tc.name,
        arguments: tc.arguments,
        hasOutput: false,
      };
      if (tc.id) {
        toolStepById.set(tc.id, step);
      }
      currentAssistant!.activities.push({ kind: 'tool', step });
      currentAssistant!.toolCount += 1;
    });

    const hasContent = Boolean(m.content && m.content.trim().length > 0);
    if (m.role === 'assistant' && m.usage) {
      const u = m.usage;
      currentAssistant.usage ??= { prompt: 0, completion: 0, cached: 0, rounds: 0 };
      currentAssistant.usage.prompt += u.prompt_tokens || 0;
      currentAssistant.usage.completion += u.completion_tokens || 0;
      currentAssistant.usage.cached += u.cached_tokens || 0;
      currentAssistant.usage.rounds += 1;
    }
    if (hasContent && m.content) {
      if (rawTools.length > 0) {
        currentAssistant.activities.push({
          kind: 'note',
          key: `note-${idx}`,
          text: m.content,
        });
      } else {
        currentAssistant.finalContents.push(m.content);
      }
    }
  });

  flushAssistant();

  // Pending mid-turn sends (steer/queue/redirect): appended optimistically
  // by App while the turn runs so the user sees their message instantly.
  // Loaded transcripts never contain these (they settle into real user
  // rows once consumed), so appending here cannot duplicate them.
  for (const p of pendingMessages ?? []) {
    const body = [p.text, ...(p.images ?? [])].filter(Boolean).join('\n\n');
    if (!body.trim()) continue;
    flushAssistant();
    turns.push({
      kind: 'user',
      content: body,
      key: `pending-${p.id}`,
      pendingId: p.id,
      pendingMode: p.mode,
    });
  }

  return turns;
}

const STARTER_PROMPTS: Array<{ text: string; kind: 'doc' | 'term' | 'wrench' }> = [
  { text: 'Inspect this workspace and summarize its architecture', kind: 'doc' },
  { text: 'Run git status and explain recent changes', kind: 'term' },
  { text: 'Check failing tests or compiler warnings', kind: 'wrench' },
];

function formatActivityLabel(
  turn: Extract<RenderTurn, { kind: 'assistant' }>,
  isLive: boolean,
  durationSecs?: number
): string {
  if (isLive) {
    if (durationSecs && durationSecs >= 2) {
      return `Working for ${formatShortDuration(durationSecs)}`;
    }
    return 'Working';
  }
  if (durationSecs && durationSecs >= 1) {
    return `Worked for ${formatShortDuration(durationSecs)}`;
  }
  const steps = turn.toolCount + turn.reasoningCount;
  if (steps <= 0) return 'Worked';
  return `Worked · ${steps} ${steps === 1 ? 'step' : 'steps'}`;
}

/**
 * In-conversation indicator shown while a turn is running but has produced no
 * activity yet (the first seconds after sending, before any reasoning/tool event).
 * The elapsed counter ticks in this component's own state only, so the 1s update
 * never re-renders the transcript around it.
 */
const ThinkingIndicator: React.FC = React.memo(() => {
  const [elapsedSecs, setElapsedSecs] = useState(0);

  useEffect(() => {
    const timer = window.setInterval(() => setElapsedSecs((s) => s + 1), 1000);
    return () => window.clearInterval(timer);
  }, []);

  return (
    <div className="thinking-indicator" role="status" aria-live="polite">
      <span className="thinking-word">
        Working{elapsedSecs >= 2 ? ` for ${formatShortDuration(elapsedSecs)}` : ''}
      </span>
    </div>
  );
});

interface AssistantTurnRowProps {
  turn: Extract<RenderTurn, { kind: 'assistant' }>;
  workspaceRoot?: string;
  artifactsByToolCallId?: Record<string, ArtifactInfo[]>;
  artifactContentUrl?: (artifactId: string) => string;
  sessionId?: string | null;
  subagentProgress?: Record<string, SubagentProgressInfo>;
  onOpenDrawer?: (tab: ActiveDrawerTab) => void;
  onOpenSideDoc?: (doc: SidePanelDoc) => void;
  isLive: boolean;
  taskStatus?: TaskRunStatus | null;
  isActivityOpen: boolean;
  durationSecs?: number;
  expandedReasoning: Record<string, boolean>;
  expandedTools: Record<string, boolean>;
  copied: boolean;
  onToggleActivity: (turnKey: string, isLive: boolean) => void;
  onToggleReasoning: (key: string) => void;
  onToggleTool: (id: string) => void;
  onCopy: (turn: Extract<RenderTurn, { kind: 'assistant' }>) => void;
  onQuote?: (text: string) => void;
  onFork?: () => void;
  onNotify?: (msg: string, kind?: 'info' | 'err') => void;
  bookmarked?: boolean;
  onToggleBookmark?: (turnKey: string) => void;
}

const AssistantTurnRow: React.FC<AssistantTurnRowProps> = React.memo(
  ({
    turn,
    workspaceRoot,
    artifactsByToolCallId,
    artifactContentUrl,
    sessionId,
    subagentProgress,
    onOpenDrawer,
    onOpenSideDoc,
    isLive,
    taskStatus,
    isActivityOpen,
    durationSecs,
    expandedReasoning,
    expandedTools,
    copied,
    onToggleActivity,
    onToggleReasoning,
    onToggleTool,
    onCopy,
    onQuote,
    onFork,
    onNotify,
    bookmarked,
    onToggleBookmark,
  }) => {
    const [statsOpen, setStatsOpen] = useState(false);
    const [speaking, setSpeaking] = useState(false);
    const [groupOpen, setGroupOpen] = useState(true);
    const hasActivity = turn.activities.length > 0;
    const hasProse = turn.finalContents.length > 0;
    const groupSummary = useMemo(() => summarizeTurnActions(turn.activities), [turn.activities]);

    const toolChips = useMemo(() => {
      const counts = new Map<string, { count: number; hasErr: boolean }>();
      for (const act of turn.activities) {
        if (act.kind !== 'tool') continue;
        const prev = counts.get(act.step.name) || { count: 0, hasErr: false };
        counts.set(act.step.name, {
          count: prev.count + 1,
          hasErr: prev.hasErr || Boolean(act.step.isError),
        });
      }
      return Array.from(counts.entries()).slice(0, 4);
    }, [turn.activities]);

    // Group consecutive same-tool activities (and mixed runs) into one collapsed
    // row; expanding shows each underlying call via the existing expandedTools key.
    const groupedActivities = useMemo(() => {
      type Group =
        | { kind: 'single'; entry: ActivityEntry; idx: number }
        | { kind: 'group'; entries: ActivityEntry[]; idxs: number[]; label: string; key: string; hasErr: boolean };
      const groups: Group[] = [];
      let run: ActivityEntry[] = [];
      let runIdxs: number[] = [];
      const flushRun = () => {
        if (run.length === 0) return;
        if (run.length === 1) {
          groups.push({ kind: 'single', entry: run[0], idx: runIdxs[0] });
        } else {
          const names = run.map((e) => (e.kind === 'tool' ? e.step.name : e.kind === 'orphan' ? 'output' : 'tool'));
          const uniq = Array.from(new Set(names));
          const label = uniq.length === 1 ? toolLabel(uniq[0]) : 'Mixed tools';
          const hasErr = run.some((e) => (e.kind === 'tool' && e.step.isError) || (e.kind === 'orphan' && e.isError));
          groups.push({ kind: 'group', entries: [...run], idxs: [...runIdxs], label, key: `grp-${turn.key}-${runIdxs[0]}`, hasErr });
        }
        run = [];
        runIdxs = [];
      };
      turn.activities.forEach((entry, i) => {
        if (entry.kind === 'tool') {
          if (run.length > 0) {
            const lastEntry = run[run.length - 1];
            const lastName = lastEntry.kind === 'tool' ? lastEntry.step.name : null;
            if (lastName !== entry.step.name) flushRun();
          }
          run.push(entry);
          runIdxs.push(i);
        } else {
          flushRun();
          groups.push({ kind: 'single', entry, idx: i });
        }
      });
      flushRun();
      return groups;
    }, [turn.activities, turn.key]);

    const handleSpeak = async () => {
      const fullText = turn.finalContents.join('\n\n').trim();
      if (!fullText || speaking) return;
      setSpeaking(true);
      try {
        const blob = await api.synthesizeSpeech(fullText.slice(0, 2000));
        const url = URL.createObjectURL(blob);
        const audio = new Audio(url);
        audio.onended = () => {
          URL.revokeObjectURL(url);
          setSpeaking(false);
        };
        audio.onerror = () => {
          URL.revokeObjectURL(url);
          setSpeaking(false);
        };
        await audio.play();
      } catch (e) {
        setSpeaking(false);
        onNotify?.(`TTS unavailable: ${String(e)}`, 'err');
      }
    };

    return (
      <div className="turn-assistant" data-turn-key={turn.key}>
        {hasActivity && (
          <div className="activity-group">
            <button
              type="button"
              className={`ag-worked-btn ${isLive ? 'is-live' : ''}`}
              onClick={() => onToggleActivity(turn.key, isLive)}
              aria-expanded={isActivityOpen}
            >
              <span className={isLive ? 'ag-worked-shimmer' : undefined}>
                {formatActivityLabel(turn, isLive, durationSecs)}
              </span>
              {isActivityOpen ? (
                <ChevronDown size={13} className="ag-inline-chev" />
              ) : (
                <ChevronRight size={13} className="ag-inline-chev" />
              )}
            </button>

            {isActivityOpen && (
              <div className="ag-group-wrap">
                {turn.toolCount > 0 && (
                  <button
                    type="button"
                    className="ag-group-btn"
                    onClick={() => setGroupOpen((v) => !v)}
                    aria-expanded={groupOpen}
                  >
                    <span>{groupSummary}</span>
                    {groupOpen ? (
                      <ChevronDown size={13} className="ag-inline-chev" />
                    ) : (
                      <ChevronRight size={13} className="ag-inline-chev" />
                    )}
                  </button>
                )}

                {(turn.toolCount === 0 || groupOpen) && (
                  <div className="activity-trace ag-timeline">
                    {turn.activities.map((entry, entryIdx) => {
                      if (entry.kind === 'reasoning') {
                        const rKey = `${turn.key}-${entry.key}`;
                        const isLastEntry = entryIdx === turn.activities.length - 1;
                        const rOpen =
                          expandedReasoning[rKey] !== undefined
                            ? expandedReasoning[rKey]
                            : isLive && isLastEntry;

                        return (
                          <div key={rKey} className="ag-step-wrap">
                            <button
                              type="button"
                              className="ag-step-row"
                              onClick={() => onToggleReasoning(rKey)}
                              aria-expanded={rOpen}
                            >
                              <span className="ag-step-verb">Thought</span>
                              {rOpen ? (
                                <ChevronDown size={12} className="ag-inline-chev" />
                              ) : (
                                <ChevronRight size={12} className="ag-inline-chev" />
                              )}
                            </button>
                            {rOpen && <div className="thinking-body">{entry.text}</div>}
                          </div>
                        );
                      }

                      if (entry.kind === 'note') {
                        return (
                          <div key={`${turn.key}-${entry.key}`} className="activity-note">
                            {entry.text}
                          </div>
                        );
                      }

                      if (entry.kind === 'orphan') {
                        const oKey = `${turn.key}-${entry.key}`;
                        const open = Boolean(expandedTools[oKey]);
                        const preview = firstOutputLine(entry.output) || 'Tool output';
                        return (
                          <div key={oKey} className="ag-step-wrap">
                            <button
                              type="button"
                              className="ag-step-row"
                              aria-expanded={open}
                              onClick={() => onToggleTool(oKey)}
                            >
                              <span className="ag-step-verb">Output</span>
                              <span className="ag-step-target" title={preview}>{truncateEnd(preview, 64)}</span>
                              {entry.isError && <span className="ag-step-err">Failed</span>}
                              {open ? <ChevronDown size={12} className="ag-inline-chev" /> : <ChevronRight size={12} className="ag-inline-chev" />}
                            </button>
                            {open && (
                              <div className="tool-step-drawer">
                                <ToolResultPreview output={entry.output} isError={entry.isError} />
                              </div>
                            )}
                          </div>
                        );
                      }

                      const tc = entry.step;
                      const open = Boolean(expandedTools[tc.id]);
                      const primary = primaryTarget(tc.name, tc.arguments, workspaceRoot);
                      const params = extraParams(primary, tc.arguments, workspaceRoot);
                      const isActiveRunning = !tc.hasOutput && isLive;
                      const errorLine = tc.isError ? firstOutputLine(tc.output) : '';
                      const subHeader = subagentCardHeader(tc.name, tc.arguments);
                      const isSubagent = Boolean(subHeader);
                      const rawPath = typeof primary?.raw === 'string' ? primary.raw : primary?.value ?? '';
                      const lowerName = tc.name.toLowerCase();
                      const isEdit = isEditTool(lowerName);
                      const isCmd = lowerName === 'terminal' || lowerName.includes('shell') || lowerName.includes('exec');
                      const isRead = lowerName === 'read_file' || lowerName === 'view_image';
                      const isSearch = lowerName.includes('search') || lowerName.includes('grep') || lowerName.includes('find');
                      const isList = lowerName === 'list_files';
                      const editStats = isEdit ? computeEditStats(tc.name, tc.arguments) : null;
                      const todoRows = tc.name === 'todo_list' && tc.hasOutput ? parseTodoLines(tc.output ?? '') : [];
                      const todoDone = todoRows.filter((r) => r.status === 'done').length;
                      const todoLabel = tc.name === 'todo_list'
                        ? (todoRows.length > 1 ? `Todos: ${todoDone}/${todoRows.length} done` : null)
                        : null;
                      const subTaskId = argsString(tc.arguments, 'id', 'task_id', 'subagent_id')
                        ?? firstString(tasksArray(tc.arguments)?.[0], 'id', 'task_id');
                      const subProgress = subTaskId && subagentProgress ? subagentProgress[subTaskId] : undefined;
                      const subStatus = isSubagent ? subagentStatusFromStep(tc, subProgress) : null;
                      const subAgentName = subHeader?.agent ?? 'general';
                      const subGoal = subHeader?.goal ?? '';
                      const subCount = subHeader?.count ?? 1;
                      const subToolsLabel = (() => {
                        const out = tc.output ?? '';
                        const m = /tools?\s+(\d+)\s*\/?\s*(\d+)?/i.exec(out);
                        if (m) return m[2] ? `tools ${m[1]}/${m[2]}` : `tools ${m[1]}`;
                        return undefined;
                      })();

                      if (isSubagent && subHeader) {
                        return (
                          <div
                            key={tc.id}
                            className={`subagent-card is-${subStatus?.status ?? 'running'}`}
                            data-subagent-id={subTaskId ?? undefined}
                          >
                            <button
                              type="button"
                              className="subagent-card-head"
                              aria-expanded={open}
                              onClick={() => onToggleTool(tc.id)}
                            >
                              <span className="subagent-card-icon"><Bot size={15} /></span>
                              <span className="subagent-card-main">
                                <span className="subagent-card-title" title={`${subAgentName}: ${subGoal}`}>
                                  {subAgentName}: {truncateEnd(subGoal || subHeader.label, 90)}
                                  {subCount > 1 ? ` (+${subCount - 1} more)` : ''}
                                </span>
                                {(subStatus?.activity || subToolsLabel) && (
                                  <span className="subagent-card-activity" title={subStatus?.activity}>
                                    {subStatus?.activity ?? subToolsLabel}
                                    {subToolsLabel && subStatus?.activity ? ` · ${subToolsLabel}` : ''}
                                  </span>
                                )}
                              </span>
                              <StatusPill status={subStatus?.status ?? 'running'} />
                              <ChevronDown size={13} className={`tool-chevron ${open ? 'open' : ''}`} />
                            </button>
                            {open && (
                              <div className="subagent-card-body">
                                {subGoal && <div className="subagent-card-goal" title={subGoal}>{subGoal}</div>}
                                <div className="subagent-detail-grid tabular-nums">
                                  <span>agent <b>{subAgentName}</b></span>
                                  {subTaskId && <span>id <b>{subTaskId}</b></span>}
                                  <span>status <b>{subStatus?.status ?? 'running'}</b></span>
                                  {subToolsLabel && <span>{subToolsLabel}</span>}
                                  {subCount > 1 && <span>tasks <b>{subCount}</b></span>}
                                </div>
                                {tc.hasOutput ? (
                                  <ToolResultPreview output={tc.output ?? ''} isError={tc.isError} toolName={tc.name} />
                                ) : (
                                  !isActiveRunning && <div className="tool-result-empty">No output recorded</div>
                                )}
                                {params.length > 0 && (
                                  <div className="tool-params">
                                    {params.map((param) => (
                                      <div key={param.key} className="tool-param">
                                        <span className="tool-param-label">{param.key}</span>
                                        <span className="tool-param-value" title={param.raw}>{param.value}</span>
                                      </div>
                                    ))}
                                  </div>
                                )}
                                <div className="subagent-card-actions">
                                  {sessionId && !tc.hasOutput && (
                                    <button
                                      type="button"
                                      className="turn-action-btn"
                                      title="Stop this subagent"
                                      onClick={(e) => { e.stopPropagation(); void api.killTask(sessionId, subTaskId ?? tc.id, 'subagent').catch(() => {}); }}
                                    >
                                      <OctagonX size={12} /><span>Stop</span>
                                    </button>
                                  )}
                                  {sessionId && subTaskId && subStatus?.status === 'running' && (
                                    <>
                                      <button type="button" className="turn-action-btn" title="Pause subagent"
                                        onClick={(e) => { e.stopPropagation(); void api.controlTask(sessionId, subTaskId, 'pause').catch(() => {}); }}>
                                        <Pause size={12} /><span>Pause</span>
                                      </button>
                                      <button type="button" className="turn-action-btn" title="Message subagent (open Tasks)"
                                        onClick={(e) => { e.stopPropagation(); onOpenDrawer?.('tasks'); }}>
                                        <MessageSquare size={12} /><span>Message</span>
                                      </button>
                                    </>
                                  )}
                                  {sessionId && subTaskId && subStatus?.status === 'paused' && (
                                    <button type="button" className="turn-action-btn" title="Resume subagent"
                                      onClick={(e) => { e.stopPropagation(); void api.controlTask(sessionId, subTaskId, 'resume').catch(() => {}); }}>
                                      <Play size={12} /><span>Resume</span>
                                    </button>
                                  )}
                                  <button type="button" className="turn-action-btn" title="Open in Tasks drawer"
                                    onClick={(e) => { e.stopPropagation(); onOpenDrawer?.('tasks'); }}>
                                    <Layers size={12} /><span>Tasks</span>
                                  </button>
                                </div>
                              </div>
                            )}
                          </div>
                        );
                      }

                      if (isEdit && rawPath) {
                        const patchEdits = patchEditsFromArgs(tc.name, tc.arguments);
                        const oldStr = patchEdits[0]?.oldStr ?? argsString(tc.arguments, 'old_string', 'oldString', 'oldText', 'Target', 'target') ?? '';
                        const newStr = patchEdits[0]?.newStr ?? argsString(tc.arguments, 'new_string', 'newString', 'newText', 'Replacement', 'replacement') ?? '';
                        const hasDiff = Boolean(patchEdits.length > 0 || oldStr || newStr);
                        const openFile = () => {
                          if (onOpenSideDoc) {
                            onOpenSideDoc({
                              id: `file:${rawPath}`,
                              kind: 'file',
                              title: baseName(rawPath),
                              path: rawPath,
                            });
                          } else {
                            onToggleTool(tc.id);
                          }
                        };
                        const openDiff = () => {
                          if (onOpenSideDoc && hasDiff) {
                            onOpenSideDoc({
                              id: `diff:${tc.id}`,
                              kind: 'diff',
                              title: `Diff · ${baseName(rawPath)}`,
                              path: rawPath,
                              oldStr,
                              newStr,
                              hunks: patchEdits.length > 1 ? patchEdits : undefined,
                              output: tc.output,
                              isError: tc.isError,
                            });
                          } else {
                            onToggleTool(tc.id);
                          }
                        };
                        return (
                          <div key={tc.id} className="ag-step-wrap">
                            <div className="ag-step-row-split">
                              <span className="ag-step-verb">Edited</span>
                              <button
                                type="button"
                                className="ag-file-link"
                                onClick={openFile}
                                title={`Open ${rawPath}`}
                              >
                                <FileBadge path={rawPath} />
                                <span className="ag-step-file">{baseName(rawPath)}</span>
                              </button>
                              {editStats && (editStats.added > 0 || editStats.removed > 0) && (
                                <button
                                  type="button"
                                  className="ag-diff-btn tabular-nums"
                                  onClick={openDiff}
                                  title="Open diff"
                                >
                                  <span className="ag-diff-add">+{editStats.added}</span>
                                  <span className="ag-diff-del">-{editStats.removed}</span>
                                </button>
                              )}
                              {isActiveRunning ? (
                                <span className="ag-step-live">Running…</span>
                              ) : tc.isError ? (
                                <span className="ag-step-err" title={errorLine}>Failed</span>
                              ) : null}
                            </div>
                          </div>
                        );
                      }

                      if (isRead && rawPath) {
                        return (
                          <div key={tc.id} className="ag-step-wrap">
                            <div className="ag-step-row-split">
                              <span className="ag-step-verb">Read</span>
                              <button
                                type="button"
                                className="ag-file-link"
                                onClick={() => {
                                  if (onOpenSideDoc) {
                                    onOpenSideDoc({
                                      id: `file:${rawPath}`,
                                      kind: 'file',
                                      title: baseName(rawPath),
                                      path: rawPath,
                                    });
                                  } else {
                                    onToggleTool(tc.id);
                                  }
                                }}
                                title={`Open ${rawPath}`}
                              >
                                <FileBadge path={rawPath} />
                                <span className="ag-step-file">{baseName(rawPath)}</span>
                              </button>
                              {isActiveRunning ? (
                                <span className="ag-step-live">Running…</span>
                              ) : tc.isError ? (
                                <span className="ag-step-err" title={errorLine}>Failed</span>
                              ) : null}
                            </div>
                          </div>
                        );
                      }

                      // Antigravity bare-text row label by tool family
                      const renderRowLabel = () => {
                        if (todoLabel) {
                          return <span className="ag-step-target">{todoLabel}</span>;
                        }
                        if (isCmd) {
                          const cmdText = summarizeCommandLabel(rawPath || 'command');
                          return (
                            <>
                              <span className="ag-step-verb">Ran</span>
                              <span className="ag-step-target" title={rawPath}>{cmdText}</span>
                            </>
                          );
                        }
                        if (isSearch) {
                          return (
                            <>
                              <span className="ag-step-verb">Searched</span>
                              <span className="ag-step-target" title={rawPath}>{truncateEnd(rawPath || 'files', 50)}</span>
                            </>
                          );
                        }
                        if (isList) {
                          return (
                            <>
                              <span className="ag-step-verb">Listed</span>
                              <span className="ag-step-target" title={rawPath}>{rawPath ? baseName(rawPath) : 'workspace'}</span>
                            </>
                          );
                        }
                        if (lowerName === 'browser') {
                          const act = argsString(tc.arguments, 'action') ?? 'action';
                          const target = argsString(tc.arguments, 'url') ?? '';
                          return (
                            <>
                              <span className="ag-step-verb">Browser</span>
                              <span className="ag-step-target" title={target || act}>
                                {act}{target ? ` · ${truncateEnd(target, 42)}` : ''}
                              </span>
                            </>
                          );
                        }
                        return (
                          <>
                            <span className="ag-step-verb">{tc.name}</span>
                            {primary?.value && (
                              <span className="ag-step-target" title={rawPath}>
                                {truncateEnd(primary.value, 54)}
                              </span>
                            )}
                          </>
                        );
                      };

                      return (
                        <div key={tc.id} className="ag-step-wrap">
                          <button
                            type="button"
                            className="ag-step-row"
                            aria-expanded={open}
                            onClick={() => onToggleTool(tc.id)}
                          >
                            {renderRowLabel()}
                            {isActiveRunning ? (
                              <span className="ag-step-live">Running…</span>
                            ) : tc.isError ? (
                              <span className="ag-step-err" title={errorLine}>Failed</span>
                            ) : null}
                            {open ? (
                              <ChevronDown size={12} className="ag-inline-chev" />
                            ) : (
                              <ChevronRight size={12} className="ag-inline-chev" />
                            )}
                          </button>

                      {open && (
                        <div className="tool-step-drawer">
                          {tc.hasOutput && onOpenSideDoc && (
                            <div style={{ display: 'flex', justifyContent: 'flex-end' }}>
                              <button
                                type="button"
                                className="side-doc-btn"
                                onClick={() =>
                                  onOpenSideDoc({
                                    id: `out:${tc.id}`,
                                    kind: 'output',
                                    title: isCmd ? summarizeCommandLabel(rawPath || 'output') : tc.name,
                                    content: tc.output ?? '',
                                    isError: tc.isError,
                                  })
                                }
                              >
                                <ExternalLink size={11} />
                                <span>Open in panel</span>
                              </button>
                            </div>
                          )}
                          {(tc.name === 'patch' || tc.name === 'replace_string' || tc.name === 'multi_patch') ? (
                            <PatchPreview
                              path={primary?.raw && typeof primary.raw === 'string' ? primary.raw : shortenPath(primary?.value ?? '', workspaceRoot)}
                              oldStr={argsString(tc.arguments, 'old_string', 'oldString', 'oldText') ?? ''}
                              newStr={argsString(tc.arguments, 'new_string', 'newString', 'newText') ?? ''}
                              edits={patchEditsFromArgs(tc.name, tc.arguments)}
                              output={tc.output ?? ''}
                              isError={tc.isError}
                            />
                          ) : tc.hasOutput ? (
                            <ToolResultPreview output={tc.output ?? ''} isError={tc.isError} toolName={tc.name} />
                          ) : (
                            !isActiveRunning && (
                              <div className="tool-result-empty">No output recorded</div>
                            )
                          )}
                          {params.length > 0 && (
                            <div className="tool-params">
                              {params.map((param) => (
                                <div key={param.key} className="tool-param">
                                  <span className="tool-param-label">{param.key}</span>
                                  <span className="tool-param-value" title={param.raw}>
                                    {param.value}
                                  </span>
                                </div>
                              ))}
                            </div>
                          )}
                          {artifactContentUrl &&
                            (artifactsByToolCallId?.[tc.id] ?? []).length > 0 && (
                              <div className="tool-artifacts">
                                {(artifactsByToolCallId?.[tc.id] ?? []).map((artifact) => {
                                  const url = artifactContentUrl(artifact.id);
                                  const dims =
                                    artifact.width && artifact.height
                                      ? ` · ${artifact.width}×${artifact.height}`
                                      : '';
                                  return (
                                    <div key={artifact.id}>
                                      <a
                                        className="tool-artifact-link"
                                        href={url}
                                        target="_blank"
                                        rel="noreferrer"
                                        title={`${artifact.label} — open full size`}
                                      >
                                        <img
                                          className="tool-artifact-thumb"
                                          src={url}
                                          alt={artifact.label}
                                          loading="lazy"
                                        />
                                      </a>
                                      <div
                                        className="tool-artifact-caption"
                                        title={artifact.path ?? artifact.label}
                                      >
                                        {artifact.label}
                                        {dims}
                                      </div>
                                    </div>
                                  );
                                })}
                              </div>
                            )}
                        </div>
                      )}
                    </div>
                  );
                })}
                  </div>
                )}
              </div>
            )}
          </div>
        )}

        {turn.finalContents.map((prose, pIdx) => (
          <div key={`${turn.key}-p-${pIdx}`} className="assistant-prose">
            <StructuredAssistantContent content={prose} />
          </div>
        ))}

        {!isLive && taskStatus && onOpenDrawer && (
          <button
            type="button"
            className="task-status-link"
            onClick={() => onOpenDrawer('tasks')}
          >
            {taskStatus === 'running' ? 'task running' : 'task finished'}
          </button>
        )}

        {!isLive &&
          (() => {
            const footer = formatWebTurnFooter(turn);
            if (!footer || !turn.usage) return null;
            const totalIn = turn.usage.prompt || 0;
            const totalOut = turn.usage.completion || 0;
            const cached = turn.usage.cached || 0;
            const uncachedIn = Math.max(0, totalIn - cached);
            const denom = Math.max(1, totalIn + totalOut);
            const pctCached = (cached / denom) * 100;
            const pctIn = (uncachedIn / denom) * 100;
            const pctOut = (totalOut / denom) * 100;
            return (
              <div className="msg-footer-enhanced">
                <button
                  type="button"
                  className="msg-stats-btn"
                  onClick={() => setStatsOpen((v) => !v)}
                  title="Click for token breakdown"
                >
                  {footer}
                </button>
                {statsOpen && (
                  <div className="token-breakdown-popover" style={{ width: '100%' }}>
                    <div className="token-bar-track">
                      <div className="token-bar-cached" style={{ width: `${pctCached}%` }} />
                      <div className="token-bar-input" style={{ width: `${pctIn}%` }} />
                      <div className="token-bar-output" style={{ width: `${pctOut}%` }} />
                    </div>
                    <div className="token-legend-row">
                      <span>Cached: {cached.toLocaleString()}</span>
                      <span>Uncached In: {uncachedIn.toLocaleString()}</span>
                      <span>Output: {totalOut.toLocaleString()}</span>
                      <span>Rounds: {turn.usage.rounds || 1}</span>
                      <span>Tools: {turn.toolCount}</span>
                    </div>
                  </div>
                )}
              </div>
            );
          })()}

        {hasProse && !isLive && (
          <div className="turn-actions">
            <button
              type="button"
              className="turn-action-btn"
              onClick={() => onCopy(turn)}
              title="Copy response"
            >
              {copied ? (
                <>
                  <Check size={13} />
                  <span>Copied</span>
                </>
              ) : (
                <>
                  <Copy size={13} />
                  <span>Copy</span>
                </>
              )}
            </button>
            {onQuote && (
              <button
                type="button"
                className="turn-action-btn"
                onClick={() =>
                  onQuote(
                    turn.finalContents
                      .join('\n\n')
                      .slice(0, 280)
                      .split('\n')
                      .map((l) => `> ${l}`)
                      .join('\n') + '\n\n'
                  )
                }
                title="Quote into composer"
              >
                <Quote size={13} />
                <span>Quote</span>
              </button>
            )}
            <button
              type="button"
              className="turn-action-btn"
              onClick={handleSpeak}
              disabled={speaking}
              title="Read aloud (TTS)"
            >
              <Volume2 size={13} />
              <span>{speaking ? 'Speaking…' : 'Speak'}</span>
            </button>
            {onToggleBookmark && (
              <button
                type="button"
                className={`turn-action-btn msg-action-btn ${bookmarked ? 'pinned' : ''}`}
                onClick={() => onToggleBookmark(turn.key)}
                title={bookmarked ? 'Remove bookmark' : 'Bookmark turn'}
              >
                <Bookmark size={13} />
                <span>{bookmarked ? 'Saved' : 'Pin'}</span>
              </button>
            )}
            {onFork && (
              <button
                type="button"
                className="turn-action-btn"
                onClick={onFork}
                title="Fork conversation"
              >
                <GitFork size={13} />
                <span>Fork</span>
              </button>
            )}
          </div>
        )}
      </div>
    );
  }
);

const INITIAL_VISIBLE_TURNS = 35;

/** The compaction checkpoint, standing where the fold happened. Collapsed by
 *  default (one line + chevron); the full summary opens on demand, so a wall
 *  of history never drowns it — and the folded turns themselves stay visible
 *  above it as ordinary turns. */
const CompactionSummaryRow: React.FC<{
  turn: Extract<RenderTurn, { kind: 'compaction_summary' }>;
}> = ({ turn }) => {
  const [open, setOpen] = useState(false);
  const firstLine = turn.text.split('\n').find((l) => l.trim())?.trim() ?? '';
  const preview = firstLine.length > 110 ? `${firstLine.slice(0, 109)}…` : firstLine;
  return (
    <div className="turn-compaction-summary" data-turn-key={turn.key}>
      <button
        type="button"
        className="compaction-summary-row"
        onClick={() => setOpen((v) => !v)}
        aria-expanded={open}
        title="Conversation was compacted here for the model; the full history above is preserved"
      >
        <span className="compaction-summary-icon" aria-hidden="true">
          <Archive size={12} />
        </span>
        <span className="compaction-summary-title">Context compacted</span>
        {!open && preview && <span className="compaction-summary-preview">{preview}</span>}
        {open ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
      </button>
      {open && turn.text && <pre className="compaction-summary-body">{turn.text}</pre>}
    </div>
  );
};

/** Slim centered divider for a stored background completion (job or subagent).
 *  Replaces the giant user bubble the raw system text used to render as. */
const BackgroundEventRow: React.FC<{
  turn: Extract<RenderTurn, { kind: 'background_event' }>;
  onOpenDrawer?: (tab: ActiveDrawerTab) => void;
}> = ({ turn, onOpenDrawer }) => {
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const [dismissed, setDismissed] = useState(false);
  const events = turn.events;
  if (dismissed) return null;
  const isSingle = events.length === 1;
  const first = events[0];
  const completed = events.filter((e) => /completed|finished/i.test(e.status)).length;
  const failed = events.filter((e) => /failed|error/i.test(e.status)).length;
  const title = isSingle
    ? `${first.source === 'subagent' ? 'Subagent' : 'Job'} finished · ${truncateEnd(first.goal || first.id, 80)}`
    : `${events.length} finished · ${completed} completed${failed ? `, ${failed} failed` : ''}`;
  const icon = isSingle
    ? first.source === 'subagent' ? <Bot size={12} /> : <Terminal size={12} />
    : <Layers size={12} />;
  const handleCopy = () => {
    const text = events.map((e) => e.result || e.raw).join('\n\n---\n\n');
    copyToClipboard(text).then(() => { setCopied(true); setTimeout(() => setCopied(false), 1400); }).catch(() => {});
  };
  return (
    <div className="turn-background-event" data-turn-key={turn.key}>
      <button type="button" className="bg-event-row" onClick={() => setOpen((v) => !v)} aria-expanded={open} title={isSingle ? first.goal : title}>
        <span className="bg-event-icon">{icon}</span>
        <span className="bg-event-title">{title}</span>
        {isSingle && first.elapsed && <span className="bg-event-elapsed tabular-nums"><Timer size={11} /> {first.elapsed}</span>}
        <StatusPill status={isSingle ? first.status : (failed > 0 ? 'failed' : 'completed')} />
        {isSingle ? (open ? <ChevronDown size={12} /> : <ChevronRight size={12} />) : (open ? <ChevronDown size={12} /> : <ChevronRight size={12} />)}
      </button>
      {open && (
        <div className="bg-event-panel">
          {events.map((ev, i) => (
            <div key={`${ev.id}-${i}`} className="bg-event-item">
              <div className="bg-event-item-head">
                <Bot size={12} aria-hidden="true" />
                <span className="bg-event-id tabular-nums">{ev.id}</span>
                <StatusPill status={ev.status} />
                {ev.elapsed && <span className="bg-event-elapsed tabular-nums">{ev.elapsed}</span>}
              </div>
              {ev.goal && <div className="bg-event-goal" title={ev.goal}>{ev.goal}</div>}
              {ev.result && <pre className="bg-event-result">{ev.result}</pre>}
            </div>
          ))}
          <div className="bg-event-actions">
            <button type="button" className="turn-action-btn" onClick={handleCopy}>
              {copied ? <Check size={12} /> : <Copy size={12} />}<span>{copied ? 'Copied' : 'Copy result'}</span>
            </button>
            <button type="button" className="turn-action-btn" onClick={() => onOpenDrawer?.('tasks')}>
              <Layers size={12} /><span>Open Tasks</span>
            </button>
            <button type="button" className="turn-action-btn" onClick={() => setDismissed(true)}>
              <X size={12} /><span>Dismiss</span>
            </button>
          </div>
        </div>
      )}
    </div>
  );
};

function stripInternalUserPrefixes(raw: string): string {
  let text = raw.trim();
  const oobMatch = text.match(
    /^\[OUT-OF-BAND USER MESSAGE[^\]]*\]\s*([\s\S]*?)\s*\[\/OUT-OF-BAND USER MESSAGE\]$/
  );
  if (oobMatch) {
    text = oobMatch[1].trim();
  }
  while (
    text.startsWith('[PLAN MODE ACTIVE:') ||
    text.startsWith('[VOICE MODE ACTIVE:')
  ) {
    const closeIdx = text.indexOf(']');
    if (closeIdx === -1) break;
    text = text.slice(closeIdx + 1).trimStart();
  }
  return text.trim();
}

function parseUserMessageParts(content: string): { text: string; images: string[] } {
  const cleaned = stripInternalUserPrefixes(content);
  const images: string[] = [];
  const textLines: string[] = [];
  for (const line of cleaned.split('\n')) {
    const trimmed = line.trim();
    if (trimmed.startsWith('data:image/') && trimmed.includes(';base64,')) {
      images.push(trimmed);
    } else {
      textLines.push(line);
    }
  }
  return { text: textLines.join('\n').trim(), images };
}

export const ChatView: React.FC<ChatViewProps> = ({
  sessionId,
  sessionTitle,
  workspaceRoot,
  provider,
  model,
  accountLabel,
  pendingMessages = [],
  onRemovePendingMessage,
  mode,
  approvalsEnabled,
  reasoningEffort,
  contextTokens,
  contextWindow,
  queuedCount,
  artifacts = [],
  goal,
  workers,
  skills,
  pluginCommands,
  activePlugin,
  sidePanelOpen = false,
  onToggleSidePanel,
  sidePanelTab = 'browser',
  onSelectSidePanelTab,
  sidePanelWide = false,
  onToggleSidePanelWide,
  sidePanelWidth = null,
  onResizeSidePanel,
  sidePanelDocs = [],
  activeSideDocId = null,
  onOpenSideDoc,
  onSelectSideDoc,
  onCloseSideDoc,
  onArtifactsChange,
  latestTodos = [],
  onGoalChange,
  onError,
  onPluginUpdated,
  onEditPluginWithLuna,
  onNotify,
  theme = 'dark',
  composerPrefill,
  onClearComposerPrefill,
  notices,
  onDismissNotice,
  messages,
  transcriptLoading = false,
  hasEarlierTranscript = false,
  loadingEarlier = false,
  onLoadEarlier,
  turnRunning,
  sidebarOpen,
  onToggleSidebar,
  contentWidth = 'wide',
  onCycleContentWidth,
  onOpenCommandPalette,
  zenMode = false,
  onToggleZen,
  onOpenShortcuts,
  findOpen = false,
  onToggleFind,
  onOpenModelPicker,
  onOpenWorkspacePicker,
  onOpenDrawer,
  onRenameSession,
  onSummarizeSession,
  onRememberSession,
  onForkSession,
  onNewSession,
  onSendMessage,
  onSlashCommand,
  onInterrupt,
  onChangeMode,
  onSetApprovals,
  onChangeReasoning,
  pendingApproval,
  onResolveApproval,
  pendingClarify,
  onResolveClarify,
  pendingSudo,
  onResolveSudo,
  onAskApprovalQuestion,
  pinnedSkills,
  onOpenSkillPin,
  subagentProgress,
}) => {
  const [expandedActivity, setExpandedActivity] = useState<Record<string, boolean>>({});
  const [collapsedLive, setCollapsedLive] = useState<Record<string, boolean>>({});
  const [expandedReasoning, setExpandedReasoning] = useState<Record<string, boolean>>({});
  const [expandedTools, setExpandedTools] = useState<Record<string, boolean>>({});
  const [copiedTurnKey, setCopiedTurnKey] = useState<string | null>(null);
  const [findQuery, setFindQuery] = useState('');
  const [showJumpBottom, setShowJumpBottom] = useState(false);
  const [showJumpTop, setShowJumpTop] = useState(false);
  const [turnDurations, setTurnDurations] = useState<Record<string, number>>({});
  const [draggingSidePanel, setDraggingSidePanel] = useState(false);
  const liveTurnStartRef = useRef<number | null>(null);
  const [pendingBrowserCapture, setPendingBrowserCapture] =
    useState<BrowserPendingAttachment | null>(null);
  const [taskIndicator, setTaskIndicator] = useState<{
    turnKey: string;
    state: TaskRunStatus;
  } | null>(null);
  const lastAssistantKeyRef = useRef<string | null>(null);
  const consumeBrowserCapture = useCallback(() => setPendingBrowserCapture(null), []);

  useEffect(() => {
    if (!draggingSidePanel || !onResizeSidePanel) return;
    const onMove = (e: MouseEvent) => {
      const w = Math.max(320, Math.min(window.innerWidth - 320, window.innerWidth - e.clientX));
      onResizeSidePanel(w);
    };
    const onUp = () => setDraggingSidePanel(false);
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
    return () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
    };
  }, [draggingSidePanel, onResizeSidePanel]);
  const [bookmarks, setBookmarks] = useState<Record<string, boolean>>(() => {
    try {
      const raw = localStorage.getItem('luna.bookmarks.v1');
      return raw ? (JSON.parse(raw) as Record<string, boolean>) : {};
    } catch {
      return {};
    }
  });
  const toggleBookmark = useCallback((turnKey: string) => {
    setBookmarks((prev) => {
      const next = { ...prev, [turnKey]: !prev[turnKey] };
      if (!next[turnKey]) delete next[turnKey];
      try {
        localStorage.setItem('luna.bookmarks.v1', JSON.stringify(next));
      } catch {
        // ignore storage quota
      }
      return next;
    });
  }, []);
  const [visibleTurnLimit, setVisibleTurnLimit] = useState(INITIAL_VISIBLE_TURNS);

  const [renamingTitle, setRenamingTitle] = useState(false);
  const [titleDraft, setTitleDraft] = useState(sessionTitle);
  const [moreMenuOpen, setMoreMenuOpen] = useState(false);

  // Approval state
  const [approvalQuestion, setApprovalQuestion] = useState('');
  const [approvalReplies, setApprovalReplies] = useState<Array<{ q: string; a: string }>>([]);
  const [askingApproval, setAskingApproval] = useState(false);
  const [editingArgs, setEditingArgs] = useState(false);
  const [argsDraft, setArgsDraft] = useState('');
  const [argsError, setArgsError] = useState<string | null>(null);
  const [denyingWithFeedback, setDenyingWithFeedback] = useState(false);
  const [denyFeedback, setDenyFeedback] = useState('');

  // Clarify state
  const [clarifyAnswers, setClarifyAnswers] = useState<Record<number, string>>({});
  const [clarifyCustom, setClarifyCustom] = useState<Record<number, string>>({});
  const [clarifyQuestion, setClarifyQuestion] = useState('');
  const [clarifyQa, setClarifyQa] = useState<Array<{ q: string; a: string }>>([]);
  const [askingClarify, setAskingClarify] = useState(false);

  // Sudo state
  const [sudoPassword, setSudoPassword] = useState('');

  const messagesAreaRef = useRef<HTMLDivElement>(null);
  const prevTurnRunningRef = useRef(turnRunning);

  const turns = useMemo(() => buildRenderTurns(messages, pendingMessages), [messages, pendingMessages]);
  const hiddenTurnCount = Math.max(0, turns.length - visibleTurnLimit);
  const visibleTurns = useMemo(
    () => (hiddenTurnCount > 0 ? turns.slice(hiddenTurnCount) : turns),
    [turns, hiddenTurnCount]
  );

  // Auto-collapse all activity groups, reasoning blocks, and tool drawers when a turn finishes
  useEffect(() => {
    if (!prevTurnRunningRef.current && turnRunning) {
      liveTurnStartRef.current = Date.now();
    }
    if (prevTurnRunningRef.current && !turnRunning) {
      if (liveTurnStartRef.current !== null) {
        const secs = Math.max(1, Math.round((Date.now() - liveTurnStartRef.current) / 1000));
        const lastAssistant = [...turns].reverse().find((t) => t.kind === 'assistant');
        if (lastAssistant) {
          setTurnDurations((prev) => ({ ...prev, [lastAssistant.key]: secs }));
        }
        liveTurnStartRef.current = null;
      }
      setExpandedActivity({});
      setCollapsedLive({});
      setExpandedReasoning({});
      setExpandedTools({});
    }
    prevTurnRunningRef.current = turnRunning;
  }, [turnRunning, turns]);

  // Reset expansion state and windowing when switching conversations
  useEffect(() => {
    setExpandedActivity({});
    setCollapsedLive({});
    setExpandedReasoning({});
    setExpandedTools({});
    setVisibleTurnLimit(INITIAL_VISIBLE_TURNS);
    setRenamingTitle(false);
    setMoreMenuOpen(false);
  }, [sessionId]);

  useEffect(() => {
    if (pendingApproval) {
      setEditingArgs(false);
      setArgsDraft(JSON.stringify(pendingApproval.arguments ?? {}, null, 2));
      setArgsError(null);
      setDenyingWithFeedback(false);
      setDenyFeedback('');
    }
    if (pendingClarify) {
      setClarifyQuestion('');
      setClarifyQa([]);
      setAskingClarify(false);
    }
  }, [pendingApproval, pendingClarify]);

  useEffect(() => {
    if (pendingSudo) {
      setSudoPassword('');
    }
  }, [pendingSudo]);

  // Scroll anchoring: follow the tail only while the user is near the
  // bottom. Once they scroll up to read, never yank them back — not even
  // when a turn ends (the old idle branch snapped on any messages change).
  const followRef = useRef(true);
  const prevSessionForScrollRef = useRef(sessionId);
  useEffect(() => {
    const el = messagesAreaRef.current;
    if (!el) return;
    if (prevSessionForScrollRef.current !== sessionId) {
      prevSessionForScrollRef.current = sessionId;
      followRef.current = true;
    }
    const raf = requestAnimationFrame(() => {
      if (followRef.current) {
        el.scrollTop = el.scrollHeight;
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [messages, turnRunning, sessionId]);

  // Resize scroll-preserve (items 82-83): anchor distance-from-bottom across
  // viewport resizes/reflows so widening/narrowing never jumps the reader,
  // including mid-stream. Skips the first observation and is a no-op while
  // already pinned to the bottom (followRef handles tail-following).
  useEffect(() => {
    const el = messagesAreaRef.current;
    if (!el || typeof ResizeObserver === 'undefined') return;
    let lastDist = el.scrollHeight - el.scrollTop - el.clientHeight;
    let first = true;
    const ro = new ResizeObserver(() => {
      if (first) {
        first = false;
        lastDist = el.scrollHeight - el.scrollTop - el.clientHeight;
        return;
      }
      if (followRef.current) {
        lastDist = el.scrollHeight - el.scrollTop - el.clientHeight;
        return;
      }
      const nextDist = el.scrollHeight - el.scrollTop - el.clientHeight;
      if (Math.abs(nextDist - lastDist) < 1) return;
      el.scrollTop = Math.max(0, el.scrollHeight - el.clientHeight - lastDist);
      lastDist = el.scrollHeight - el.scrollTop - el.clientHeight;
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const toggleActivity = useCallback((turnKey: string, isLive: boolean) => {
    if (isLive) {
      setCollapsedLive((prev) => ({ ...prev, [turnKey]: !prev[turnKey] }));
    } else {
      setExpandedActivity((prev) => ({ ...prev, [turnKey]: !prev[turnKey] }));
    }
  }, []);

  const toggleReasoning = useCallback((key: string) => {
    setExpandedReasoning((prev) => ({ ...prev, [key]: !prev[key] }));
  }, []);

  // One open drawer at a time: expanding a call closes the last one, so a wall of
  // expanded outputs can never bury the rest of the turn.
  const toggleTool = useCallback((id: string) => {
    setExpandedTools((prev) => (prev[id] ? {} : { [id]: true }));
  }, []);

  const handleCopyAssistantTurn = useCallback(
    (turn: Extract<RenderTurn, { kind: 'assistant' }>) => {
      const text = turn.finalContents.join('\n\n').trim();
      if (!text) return;
      copyToClipboard(text)
        .then(() => {
          setCopiedTurnKey(turn.key);
          setTimeout(() => setCopiedTurnKey(null), 1800);
        })
        .catch(() => {
          onNotify?.('Copy failed — clipboard unavailable', 'err');
        });
    },
    [onNotify]
  );

  const approvalToolName =
    pendingApproval?.tool || pendingApproval?.tool_name || 'tool';

  const handleAskApproval = async () => {
    if (!approvalQuestion.trim() || !pendingApproval) return;
    setAskingApproval(true);
    try {
      const q = approvalQuestion.trim();
      const a = await onAskApprovalQuestion(
        approvalToolName,
        pendingApproval.target || null,
        q
      );
      setApprovalReplies((prev) => [...prev, { q, a }]);
      setApprovalQuestion('');
    } catch (e) {
      setApprovalReplies((prev) => [
        ...prev,
        { q: approvalQuestion.trim(), a: `Failed to query model: ${String(e)}` },
      ]);
    } finally {
      setAskingApproval(false);
    }
  };

  const handleAskClarify = async () => {
    const q = clarifyQuestion.trim();
    if (!q || !pendingClarify) return;
    setAskingClarify(true);
    try {
      const a = await onAskApprovalQuestion(null, null, q);
      setClarifyQa((prev) => [...prev, { q, a }]);
      setClarifyQuestion('');
    } catch (e) {
      setClarifyQa((prev) => [
        ...prev,
        { q, a: `Failed to query model: ${String(e)}` },
      ]);
    } finally {
      setAskingClarify(false);
    }
  };

  const handleClarifySubmit = () => {
    if (!pendingClarify) return;
    const questions =
      pendingClarify.questions && pendingClarify.questions.length > 0
        ? pendingClarify.questions
        : [{ question: pendingClarify.question || '', choices: pendingClarify.choices || [] }];

    const answers = questions.map((_, idx) => {
      const custom = (clarifyCustom[idx] || '').trim();
      if (custom) return custom;
      return clarifyAnswers[idx] || 'Skipped';
    });
    onResolveClarify(answers);
    setClarifyAnswers({});
    setClarifyCustom({});
  };

  const modelLabel = model || provider || 'default';
  const workspaceFolder =
    workspaceRoot.split('/').filter(Boolean).pop() || workspaceRoot || 'Workspace';
  const isLanding = !sessionId || (turns.length === 0 && !transcriptLoading);

  // Artifacts grouped by producing tool call, for thumbnails inside those drawers.
  const artifactsByToolCallId = useMemo(() => {
    const byCall: Record<string, ArtifactInfo[]> = {};
    for (const artifact of artifacts) {
      if (artifact.tool_call_id) {
        (byCall[artifact.tool_call_id] ??= []).push(artifact);
      }
    }
    return byCall;
  }, [artifacts]);

  const artifactContentUrl = useCallback(
    (artifactId: string) =>
      sessionId
        ? `/api/sessions/${encodeURIComponent(sessionId)}/artifacts/${encodeURIComponent(artifactId)}/content`
        : '',
    [sessionId]
  );

  // The live activity summary already reads "Thinking" once reasoning/tool events
  // exist; before the first event (or while prose streams with no activity) show
  // the standalone in-conversation indicator instead — never both.
  const lastVisibleTurn = visibleTurns[visibleTurns.length - 1];
  const lastAssistantIdx = visibleTurns.reduce(
    (acc, t, i) => (t.kind === 'assistant' ? i : acc),
    -1
  );
  const lastAssistantTurn = lastAssistantIdx >= 0 ? visibleTurns[lastAssistantIdx] : null;
  lastAssistantKeyRef.current =
    lastAssistantTurn?.kind === 'assistant' ? lastAssistantTurn.key : null;
  useEffect(() => {
    if (!sessionId) {
      setTaskIndicator(null);
      return;
    }
    let cancelled = false;
    let sawRunning = false;
    setTaskIndicator(null);
    const refresh = async () => {
      try {
        const res = await api.listJobs(sessionId);
        if (cancelled) return;
        const running = (res.jobs || []).some((j) =>
          j.status.trim().toLowerCase().startsWith('running')
        );
        if (running) {
          sawRunning = true;
          const turnKey = lastAssistantKeyRef.current;
          if (turnKey) {
            setTaskIndicator({ turnKey, state: 'running' });
          }
        } else {
          setTaskIndicator((prev) =>
            sawRunning && prev ? { ...prev, state: 'finished' } : prev
          );
        }
      } catch {
        // Best-effort status text; keep the last known state on network errors.
      }
    };
    void refresh();
    const timer = window.setInterval(() => void refresh(), TASK_STATUS_POLL_MS);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [sessionId]);
  const showThinkingIndicator =
    turnRunning &&
    !transcriptLoading &&
    !(
      lastVisibleTurn?.kind === 'assistant' &&
      (lastVisibleTurn.activities.length > 0 || lastVisibleTurn.finalContents.length > 0)
    );

  return (
    <div className="chat-view">
      {!isLanding ? (
        <header className="chat-header">
        <div className="chat-header-left">
          {!sidebarOpen && (
            <button
              type="button"
              className="icon-btn header-sidebar-toggle"
              onClick={onToggleSidebar}
              title="Open sidebar"
              aria-label="Open sidebar"
            >
              <PanelLeft size={16} />
            </button>
          )}
          {renamingTitle && sessionId ? (
            <input
              type="text"
              className="header-rename-input"
              autoFocus
              value={titleDraft}
              onChange={(e) => setTitleDraft(e.target.value)}
              onBlur={() => {
                setRenamingTitle(false);
                if (titleDraft.trim() && titleDraft.trim() !== sessionTitle) {
                  onRenameSession(titleDraft.trim());
                }
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.currentTarget.blur();
                } else if (e.key === 'Escape') {
                  setTitleDraft(sessionTitle);
                  setRenamingTitle(false);
                }
              }}
            />
          ) : (
            <button
              type="button"
              className="chat-header-title-btn"
              onClick={() => {
                if (!sessionId) return;
                setTitleDraft(sessionTitle || '');
                setRenamingTitle(true);
              }}
              title={sessionId ? 'Click to rename conversation' : undefined}
            >
              {sessionTitle || 'New conversation'}
            </button>
          )}
        </div>

        <div className="chat-header-right">
          {pinnedSkills && pinnedSkills.length > 0 && (
            <button
              type="button"
              className="status-chip"
              onClick={onOpenSkillPin}
              title={`Pinned skills: ${pinnedSkills.join(', ')}. Click to manage.`}
              style={{ cursor: 'pointer', gap: '5px' }}
            >
              <Pin size={11} className="text-accent" />
              <span>{pinnedSkills.length} pinned</span>
            </button>
          )}

          {goal && goal.running && (
            <button
              type="button"
              className="status-chip status-chip-live"
              onClick={() => onOpenDrawer('tasks')}
              title={`Goal loop: ${goal.objective}`}
            >
              <span className="pulse-dot" />
              <span className="tabular-nums">
                Goal {goal.iteration}/{goal.max_iterations}
              </span>
            </button>
          )}

          {sessionId && (
            <div className="header-actions-group">
              {onToggleSidePanel && (
                <button
                  type="button"
                  className={`header-action-btn ${sidePanelOpen ? 'active' : ''}`}
                  onClick={onToggleSidePanel}
                  title="Toggle side panel (Browser, Tasks, Diffs, Files, Media)"
                  aria-label="Toggle side panel"
                >
                  <PanelRight size={15} />
                  {subagentProgress && Object.keys(subagentProgress).length > 0 && (
                    <span className="header-badge-num tabular-nums">
                      {Object.keys(subagentProgress).length}
                    </span>
                  )}
                </button>
              )}

              <div className="header-more-wrap">
                <button
                  type="button"
                  className="header-action-btn"
                  onClick={() => setMoreMenuOpen((v) => !v)}
                  title="More actions"
                  aria-label="More actions"
                >
                  <MoreHorizontal size={15} />
                </button>
                {moreMenuOpen && (
                  <div
                    className="header-dropdown"
                    onMouseLeave={() => setMoreMenuOpen(false)}
                  >
                    {onCycleContentWidth && (
                      <button
                        type="button"
                        className="header-dropdown-item"
                        onClick={() => {
                          setMoreMenuOpen(false);
                          onCycleContentWidth();
                        }}
                      >
                        <Maximize2 size={13} />
                        <span>Width: {contentWidth}</span>
                      </button>
                    )}
                    {onToggleZen && (
                      <button
                        type="button"
                        className="header-dropdown-item"
                        onClick={() => {
                          setMoreMenuOpen(false);
                          onToggleZen();
                        }}
                      >
                        <Minimize2 size={13} />
                        <span>{zenMode ? 'Exit Zen Mode' : 'Zen Mode'}</span>
                      </button>
                    )}
                    {onOpenShortcuts && (
                      <button
                        type="button"
                        className="header-dropdown-item"
                        onClick={() => {
                          setMoreMenuOpen(false);
                          onOpenShortcuts();
                        }}
                      >
                        <Keyboard size={13} />
                        <span>Shortcuts</span>
                      </button>
                    )}
                    <button
                      type="button"
                      className="header-dropdown-item"
                      onClick={() => {
                        setMoreMenuOpen(false);
                        onSummarizeSession();
                      }}
                    >
                      <Sparkles size={13} />
                      <span>Summarize & new chat</span>
                    </button>
                    <button
                      type="button"
                      className="header-dropdown-item"
                      onClick={() => {
                        setMoreMenuOpen(false);
                        onRememberSession();
                      }}
                    >
                      <Sparkles size={13} />
                      <span>Remember now</span>
                    </button>
                    <button
                      type="button"
                      className="header-dropdown-item"
                      onClick={() => {
                        setMoreMenuOpen(false);
                        onForkSession();
                      }}
                    >
                      <GitFork size={13} />
                      <span>Fork conversation</span>
                    </button>
                    <button
                      type="button"
                      className="header-dropdown-item"
                      onClick={() => {
                        setMoreMenuOpen(false);
                        onOpenDrawer('usage');
                      }}
                    >
                      <Activity size={13} />
                      <span>Usage & system health</span>
                    </button>
                  </div>
                )}
              </div>
            </div>
          )}
        </div>
      </header>
      ) : (
        (!sidebarOpen || (sessionId && onToggleSidePanel)) && (
          <div
            className="landing-floating-bar"
            style={{
              left: 12,
              right: 12,
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              pointerEvents: 'none',
            }}
          >
            <div style={{ pointerEvents: 'auto' }}>
              {!sidebarOpen && (
                <button
                  type="button"
                  className="icon-btn header-sidebar-toggle"
                  onClick={onToggleSidebar}
                  title="Open sidebar"
                  aria-label="Open sidebar"
                >
                  <PanelLeft size={16} />
                </button>
              )}
            </div>
            {sessionId && onToggleSidePanel && (
              <button
                type="button"
                className={`header-action-btn ${sidePanelOpen ? 'active' : ''}`}
                style={{ pointerEvents: 'auto' }}
                onClick={onToggleSidePanel}
                title="Toggle side panel"
                aria-label="Toggle side panel"
              >
                <PanelRight size={15} />
              </button>
            )}
          </div>
        )
      )}

      {notices.length > 0 && (
        <div className="notices-strip" aria-live="polite" aria-atomic="false">
          {notices.map((n) => (
            <div
              key={n.id}
              role={n.kind === 'err' ? 'alert' : undefined}
              className={`notice-pill ${n.kind === 'err' ? 'notice-pill-err' : ''}`}
            >
              <span>{n.text}</span>
              <button
                type="button"
                className="notice-close"
                onClick={() => onDismissNotice(n.id)}
                aria-label="Dismiss"
              >
                ×
              </button>
            </div>
          ))}
        </div>
      )}

      <div
        className={`chat-split-layout ${
          sessionId && sidePanelOpen
            ? `side-open${sidePanelWide ? ' side-wide' : ''}`
            : ''
        }`}
        style={
          sessionId && sidePanelOpen && sidePanelWidth && !sidePanelWide
            ? ({ '--side-panel-width': `${sidePanelWidth}px` } as React.CSSProperties)
            : undefined
        }
      >
        <div className="chat-main-pane" style={{ position: 'relative' }}>
          {findOpen && (
            <div className="chat-find-bar">
              <Search size={13} style={{ color: 'var(--text-muted)' }} />
              <input
                type="text"
                className="chat-find-input"
                autoFocus
                placeholder="Find in conversation…"
                value={findQuery}
                onChange={(e) => setFindQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Escape') onToggleFind?.();
                  if (e.key === 'Enter' && findQuery.trim()) {
                    const q = findQuery.trim().toLowerCase();
                    const match = visibleTurns.find((t) =>
                      t.kind === 'user'
                        ? t.content.toLowerCase().includes(q)
                        : t.kind === 'assistant'
                          ? t.finalContents.join('\n').toLowerCase().includes(q)
                          : t.kind === 'compaction_summary'
                            ? t.text.toLowerCase().includes(q)
                            : t.events.some((e) => `${e.id} ${e.goal} ${e.result}`.toLowerCase().includes(q))
                    );
                    if (match) {
                      document
                        .querySelector(`[data-turn-key="${CSS.escape(match.key)}"]`)
                        ?.scrollIntoView({ behavior: 'smooth', block: 'center' });
                    }
                  }
                }}
              />
              {findQuery.trim() && (
                <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                  {
                    visibleTurns.filter((t) => {
                      const q = findQuery.trim().toLowerCase();
                      return t.kind === 'user'
                        ? t.content.toLowerCase().includes(q)
                        : t.kind === 'assistant'
                          ? t.finalContents.join('\n').toLowerCase().includes(q)
                          : t.kind === 'compaction_summary'
                            ? t.text.toLowerCase().includes(q)
                            : t.events.some((e) => `${e.id} ${e.goal} ${e.result}`.toLowerCase().includes(q));
                    }).length
                  }{' '}
                  matches
                </span>
              )}
              <button
                type="button"
                className="header-chip-btn"
                onClick={() => {
                  setFindQuery('');
                  onToggleFind?.();
                }}
              >
                Close
              </button>
            </div>
          )}
          <div
            className="messages-area"
            ref={messagesAreaRef}
            onScroll={(e) => {
              const el = e.currentTarget;
              const distance = el.scrollHeight - el.scrollTop - el.clientHeight;
              followRef.current = distance < 260;
              setShowJumpBottom(distance > 220);
              setShowJumpTop(el.scrollTop > 220);
            }}
          >
            <div className="messages-column">
          {(hiddenTurnCount > 0 || hasEarlierTranscript) && (
            <div className="load-earlier-wrap">
              <button
                type="button"
                className="load-earlier-btn"
                disabled={loadingEarlier}
                onClick={() => {
                  const el = messagesAreaRef.current;
                  const prevHeight = el ? el.scrollHeight : 0;
                  // Reveal locally first; only fetch the next server page once
                  // everything loaded is on screen (one request per gesture).
                  if (hiddenTurnCount > 0) {
                    setVisibleTurnLimit((v) => v + 40);
                  } else {
                    onLoadEarlier?.();
                  }
                  // Anchor compensation: prepended turns grow scrollHeight;
                  // shift scrollTop by the delta so the first visible turn
                  // stays put instead of jumping down.
                  if (el) {
                    requestAnimationFrame(() => {
                      const delta = el.scrollHeight - prevHeight;
                      if (delta > 0) el.scrollTop += delta;
                    });
                  }
                }}
              >
                {loadingEarlier
                  ? 'Loading earlier messages…'
                  : hiddenTurnCount > 0
                    ? `Show earlier messages (${hiddenTurnCount} hidden)`
                    : 'Show earlier messages'}
              </button>
            </div>
          )}

          {!sessionId ? (
            <div className="chat-landing-stage">
              <div className="chat-landing-hero">
                <h1 className="chat-empty-title">What can I help with?</h1>
                <p className="chat-empty-subtitle">
                  {workspaceFolder} : {provider || 'default'} / {modelLabel}
                </p>
                {pinnedSkills && pinnedSkills.length > 0 && (
                  <div
                    style={{
                      display: 'flex',
                      flexWrap: 'wrap',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: '6px',
                      marginTop: '8px',
                    }}
                  >
                    <span
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: '4px',
                        fontSize: '0.78rem',
                        color: 'var(--text-muted)',
                      }}
                    >
                      <Pin size={12} className="text-accent" />
                      Pinned skills:
                    </span>
                    {pinnedSkills.map((s) => (
                      <button
                        key={s}
                        type="button"
                        onClick={onOpenSkillPin}
                        title={`Skill '${s}' is pinned. Click to manage.`}
                        style={{
                          background: 'rgba(56, 189, 248, 0.1)',
                          color: 'var(--accent, #38bdf8)',
                          border: '1px solid rgba(56, 189, 248, 0.25)',
                          borderRadius: '12px',
                          padding: '2px 8px',
                          fontSize: '0.74rem',
                          fontWeight: 600,
                          cursor: 'pointer',
                        }}
                      >
                        {s}
                      </button>
                    ))}
                  </div>
                )}
                <div style={{ marginTop: '14px' }}>
                  <button type="button" className="btn btn-primary" onClick={onNewSession}>
                    <Plus size={15} />
                    <span>New Chat</span>
                  </button>
                </div>
              </div>
            </div>
          ) : transcriptLoading && turns.length === 0 ? (
            <div className="chat-loading" role="status">
              Loading conversation…
            </div>
          ) : turns.length === 0 ? (
            <div className="chat-landing-stage">
              <div className="chat-landing-hero">
                <h1 className="chat-empty-title">What can I help with?</h1>
                <p className="chat-empty-subtitle">
                  <button
                    type="button"
                    className="landing-subtitle-btn"
                    onClick={onOpenWorkspacePicker}
                    title={`Workspace: ${workspaceRoot}`}
                  >
                    {workspaceFolder}
                  </button>
                  {' : '}
                  <button
                    type="button"
                    className="landing-subtitle-btn"
                    onClick={(e) => onOpenModelPicker(e.currentTarget.getBoundingClientRect())}
                    title="Switch provider or model"
                  >
                    {provider || 'default'} / {modelLabel}
                  </button>
                </p>

                {pinnedSkills && pinnedSkills.length > 0 && (
                  <div
                    style={{
                      display: 'flex',
                      flexWrap: 'wrap',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: '6px',
                      marginBottom: '10px',
                    }}
                  >
                    <span
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: '4px',
                        fontSize: '0.78rem',
                        color: 'var(--text-muted)',
                      }}
                    >
                      <Pin size={12} className="text-accent" />
                      Pinned skills:
                    </span>
                    {pinnedSkills.map((s) => (
                      <button
                        key={s}
                        type="button"
                        onClick={onOpenSkillPin}
                        title={`Skill '${s}' is pinned and active on every turn. Click to manage.`}
                        style={{
                          background: 'rgba(56, 189, 248, 0.1)',
                          color: 'var(--accent, #38bdf8)',
                          border: '1px solid rgba(56, 189, 248, 0.25)',
                          borderRadius: '12px',
                          padding: '2px 8px',
                          fontSize: '0.74rem',
                          fontWeight: 600,
                          cursor: 'pointer',
                        }}
                      >
                        {s}
                      </button>
                    ))}
                  </div>
                )}

                <div className="chat-landing-composer-wrap">
                  <Composer
                    sessionId={sessionId}
                    workspaceRoot={workspaceRoot}
                    showWorkspacePicker={false}
                    landingMode={true}
                    provider={provider}
                    model={model}
                    accountLabel={accountLabel}
                    mode={mode}
                    reasoningEffort={reasoningEffort}
                    contextTokens={contextTokens}
                    contextWindow={contextWindow}
                    queuedCount={queuedCount}
                    turnRunning={turnRunning}
                    workers={workers}
                    skills={skills}
                    pluginCommands={pluginCommands}
                    composerPrefill={composerPrefill}
                    onClearComposerPrefill={onClearComposerPrefill}
                    pendingCapture={pendingBrowserCapture}
                    onConsumePendingCapture={consumeBrowserCapture}
                    onSend={onSendMessage}
                    onSlashCommand={onSlashCommand}
                    onInterrupt={onInterrupt}
                    approvalsEnabled={approvalsEnabled}
                    onSetApprovals={onSetApprovals}
                    onChangeMode={onChangeMode}
                    onChangeReasoning={onChangeReasoning}
                    onOpenModelPicker={onOpenModelPicker}
                    onOpenWorkspacePicker={onOpenWorkspacePicker}
                    onOpenUsage={() => onOpenDrawer('usage')}
                    onNotify={onNotify}
                  />
                </div>

                <div className="landing-mode-toggle" role="group" aria-label="Agent mode">
                  <button
                    type="button"
                    className={`landing-mode-btn ${mode === 'plan' ? 'active' : ''}`}
                    onClick={() => onChangeMode('plan')}
                    title="Conversational / read-only chat mode"
                  >
                    Chat
                  </button>
                  <button
                    type="button"
                    className={`landing-mode-btn ${mode !== 'plan' ? 'active' : ''}`}
                    onClick={() => onChangeMode('default')}
                    title="One prompt, one turn, then wait (approvals are separate)"
                  >
                    {mode === 'work' ? 'Default · Work' : 'Default'}
                  </button>
                </div>

                <div className="starter-stack">
                  {STARTER_PROMPTS.map((item) => (
                    <button
                      key={item.text}
                      type="button"
                      className="starter-row"
                      onClick={() => onSendMessage(item.text)}
                    >
                      <span className="starter-row-icon">
                        {item.kind === 'doc' ? (
                          <FileText size={15} />
                        ) : item.kind === 'term' ? (
                          <Laptop size={15} />
                        ) : (
                          <Wrench size={15} />
                        )}
                      </span>
                      <span className="starter-row-text">{item.text}</span>
                    </button>
                  ))}
                </div>
              </div>
            </div>
          ) : (
            visibleTurns.map((turn, turnIdx) => {
              if (turn.kind === 'compaction_summary') {
                return <CompactionSummaryRow key={turn.key} turn={turn} />;
              }

              if (turn.kind === 'background_event') {
                return (
                  <BackgroundEventRow
                    key={turn.key}
                    turn={turn}
                    onOpenDrawer={onOpenDrawer}
                  />
                );
              }

              if (turn.kind === 'user') {
                const parsed = parseUserMessageParts(turn.content);
                const pendingLabel =
                  turn.pendingMode === 'steer'
                    ? 'Steering live turn…'
                    : turn.pendingMode === 'queue'
                      ? 'Queued for next turn'
                      : turn.pendingMode === 'redirect'
                        ? 'Redirecting live turn…'
                        : null;
                return (
                  <div key={turn.key} className={`turn-user${turn.pendingId ? ' is-pending' : ''}`}>
                    <div className={`user-bubble${turn.pendingId ? ' is-pending' : ''}`}>
                      {parsed.images.length > 0 && (
                        <div className="user-bubble-images">
                          {parsed.images.map((src, i) => (
                            <img key={i} src={src} alt={`Attachment ${i + 1}`} />
                          ))}
                        </div>
                      )}
                      {parsed.text && <div>{parsed.text}</div>}
                      {turn.pendingId && (
                        <div className="pending-message-meta">
                          <span className="pending-message-dot" aria-hidden="true" />
                          <span>{pendingLabel}</span>
                          {onRemovePendingMessage && (
                            <button
                              type="button"
                              className="action-btn pending-message-remove"
                              aria-label="Remove pending message"
                              title="Remove (undoes the local preview; the agent may still receive it)"
                              onClick={() => onRemovePendingMessage(turn.pendingId!)}
                            >
                              <X size={12} />
                            </button>
                          )}
                        </div>
                      )}
                    </div>
                  </div>
                );
              }

              const isLastTurn = turnIdx === visibleTurns.length - 1;
              const isLive = isLastTurn && turnRunning;
              const isActivityOpen = isLive
                ? !collapsedLive[turn.key]
                : Boolean(expandedActivity[turn.key]);

              return (
                <AssistantTurnRow
                  key={turn.key}
                  turn={turn}
                  workspaceRoot={workspaceRoot}
                  artifactsByToolCallId={artifactsByToolCallId}
                  artifactContentUrl={artifactContentUrl}
                  sessionId={sessionId}
                  subagentProgress={subagentProgress}
                  onOpenDrawer={onOpenDrawer}
                  onOpenSideDoc={onOpenSideDoc}
                  isLive={isLive}
                  taskStatus={
                    taskIndicator && turn.key === taskIndicator.turnKey
                      ? taskIndicator.state
                      : null
                  }
                  isActivityOpen={isActivityOpen}
                  durationSecs={turnDurations[turn.key]}
                  expandedReasoning={expandedReasoning}
                  expandedTools={expandedTools}
                  copied={copiedTurnKey === turn.key}
                  onToggleActivity={toggleActivity}
                  onToggleReasoning={toggleReasoning}
                  onToggleTool={toggleTool}
                  onCopy={handleCopyAssistantTurn}
                  onQuote={(text) => {
                    onClearComposerPrefill?.();
                    void text;
                    onNotify?.('Quoted snippet copied to clipboard.');
                    copyToClipboard(text).catch(() => {});
                  }}
                  onFork={onForkSession}
                  onNotify={onNotify}
                  bookmarked={Boolean(bookmarks[turn.key])}
                  onToggleBookmark={toggleBookmark}
                />
              );
            })
          )}
          {showThinkingIndicator && (
            <ThinkingIndicator key={`thinking-${sessionId}-${visibleTurns.length}`} />
          )}
        </div>
      </div>

      {sessionId && visibleTurns.length >= 4 && (
        <div className="chat-minimap-rail" aria-label="Conversation outline">
          {visibleTurns.slice(-36).map((t) => (
            <button
              key={t.key}
              type="button"
              className={`chat-minimap-tick ${t.kind === 'user' ? 'user' : ''} ${
                bookmarks[t.key] ? 'bookmarked' : ''
              }`}
              title={
                t.kind === 'user'
                  ? `You: ${t.content.slice(0, 60)}`
                  : bookmarks[t.key]
                  ? 'Bookmarked reply'
                  : 'Assistant reply'
              }
              onClick={() =>
                document
                  .querySelector(`[data-turn-key="${CSS.escape(t.key)}"]`)
                  ?.scrollIntoView({ behavior: 'smooth', block: 'center' })
              }
            />
          ))}
        </div>
      )}

      {!isLanding && showJumpTop && (
        <button
          type="button"
          className="ag-scroll-fab ag-scroll-fab-top"
          aria-label="Scroll to top"
          title="Scroll to top"
          onClick={() => {
            messagesAreaRef.current?.scrollTo({ top: 0, behavior: 'smooth' });
          }}
        >
          <ArrowUp size={15} />
        </button>
      )}

      {!isLanding && showJumpBottom && (
        <button
          type="button"
          className="ag-scroll-fab ag-scroll-fab-bottom"
          aria-label={turnRunning ? 'Follow live output' : 'Scroll to bottom'}
          title={turnRunning ? 'Follow live output' : 'Scroll to bottom'}
          onClick={() => {
            const el = messagesAreaRef.current;
            if (el) el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
            followRef.current = true;
          }}
        >
          <ArrowDown size={15} />
        </button>
      )}

      {pendingApproval && (
        <div className="modal-backdrop">
          <div className="modal-card">
            <div className="modal-header">
              <div className="modal-title-row">
                <ShieldAlert size={17} className="text-warning" />
                <span>Approve tool execution</span>
              </div>
              <span className="badge badge-mono">{approvalToolName}</span>
            </div>

            <div className="modal-body">
              {pendingApproval.fallback_reason && (
                <div className="form-group">
                  <span className="form-label">Decision model didn't answer</span>
                  <div className="code-inline-block">
                    {pendingApproval.fallback_reason}
                  </div>
                </div>
              )}

              {pendingApproval.target && (
                <div className="form-group">
                  <span className="form-label">Target</span>
                  <div className="code-inline-block">{pendingApproval.target}</div>
                </div>
              )}

              <div className="form-group">
                <div className="form-label-row">
                  <span className="form-label">
                    {pendingApproval.diff && !editingArgs ? 'Proposed diff' : 'Arguments'}
                  </span>
                  <button
                    type="button"
                    className="picker-mini-btn"
                    onClick={() => setEditingArgs((v) => !v)}
                  >
                    {editingArgs ? 'Cancel edit' : 'Edit arguments'}
                  </button>
                </div>
                {editingArgs ? (
                  <>
                    <textarea
                      className="form-textarea mono-input"
                      rows={6}
                      value={argsDraft}
                      onChange={(e) => {
                        setArgsDraft(e.target.value);
                        setArgsError(null);
                      }}
                    />
                    {argsError && <div className="text-danger">{argsError}</div>}
                  </>
                ) : (
                  <pre className="diff-view">
                    {pendingApproval.diff || JSON.stringify(pendingApproval.arguments, null, 2)}
                  </pre>
                )}
              </div>

              {denyingWithFeedback && (
                <div className="form-group">
                  <span className="form-label">Feedback for model (why you denied)</span>
                  <input
                    type="text"
                    className="form-input"
                    autoFocus
                    placeholder="e.g. Use read-only check instead…"
                    value={denyFeedback}
                    onChange={(e) => setDenyFeedback(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        const clean = denyFeedback.trim();
                        if (clean) {
                          onResolveApproval('deny_with_feedback', undefined, clean);
                        } else {
                          onResolveApproval('deny');
                        }
                        setApprovalReplies([]);
                      }
                    }}
                  />
                </div>
              )}

              {approvalReplies.length > 0 && (
                <div className="form-group">
                  <span className="form-label">Model explanation</span>
                  <div className="qa-list">
                    {approvalReplies.map((item, i) => (
                      <div key={i} className="qa-item">
                        <div className="qa-question">Q: {item.q}</div>
                        <div className="qa-answer">{item.a}</div>
                      </div>
                    ))}
                  </div>
                </div>
              )}

              <div className="form-group">
                <span className="form-label">Ask about this command before deciding</span>
                <div className="inline-input-row">
                  <input
                    type="text"
                    className="form-input"
                    placeholder="What does this command modify?"
                    value={approvalQuestion}
                    onChange={(e) => setApprovalQuestion(e.target.value)}
                    onKeyDown={(e) => e.key === 'Enter' && handleAskApproval()}
                  />
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={handleAskApproval}
                    disabled={askingApproval || !approvalQuestion.trim()}
                  >
                    {askingApproval ? 'Asking…' : 'Ask'}
                  </button>
                </div>
              </div>
            </div>

            <div className="modal-footer modal-footer-between">
              <div className="inline-row">
                {!denyingWithFeedback ? (
                  <>
                    <button
                      type="button"
                      className="btn btn-danger"
                      onClick={() => {
                        onResolveApproval('deny');
                        setApprovalReplies([]);
                      }}
                    >
                      Deny
                    </button>
                    <button
                      type="button"
                      className="btn btn-secondary"
                      onClick={() => setDenyingWithFeedback(true)}
                    >
                      Deny + feedback
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    className="btn btn-danger"
                    onClick={() => {
                      const clean = denyFeedback.trim();
                      onResolveApproval(
                        clean ? 'deny_with_feedback' : 'deny',
                        undefined,
                        clean || undefined
                      );
                      setApprovalReplies([]);
                    }}
                  >
                    Submit denial
                  </button>
                )}
              </div>

              <div className="inline-row">
                <button
                  type="button"
                  className="btn btn-secondary"
                  onClick={() => {
                    onSetApprovals?.(false);
                    onResolveApproval('run');
                    setApprovalReplies([]);
                  }}
                  title="Turn approvals off for this session and allow"
                >
                  Allow session
                </button>
                {editingArgs ? (
                  <button
                    type="button"
                    className="btn btn-primary"
                    onClick={() => {
                      try {
                        const parsed = JSON.parse(argsDraft);
                        onResolveApproval('run_with_args', parsed);
                        setApprovalReplies([]);
                      } catch (err) {
                        setArgsError(`Invalid JSON: ${String(err)}`);
                      }
                    }}
                  >
                    Run edited
                  </button>
                ) : (
                  <button
                    type="button"
                    className="btn btn-primary"
                    onClick={() => {
                      onResolveApproval('run');
                      setApprovalReplies([]);
                    }}
                  >
                    Allow
                  </button>
                )}
              </div>
            </div>
          </div>
        </div>
      )}

      {pendingClarify && (
        <div className="modal-backdrop">
          <div className="modal-card">
            <div className="modal-header">
              <div className="modal-title-row">
                <HelpCircle size={17} className="text-accent" />
                <span>Clarification requested</span>
              </div>
            </div>

            <div className="modal-body">
              {(pendingClarify.questions && pendingClarify.questions.length > 0
                ? pendingClarify.questions
                : [{ question: pendingClarify.question || '', choices: pendingClarify.choices || [] }]
              ).map((q, idx) => (
                <div key={idx} className="form-group">
                  <span className="form-label form-label-strong">{q.question}</span>
                  {(q.choices || []).length > 0 && (
                    <div className="radio-list">
                      {(q.choices || []).map((choice) => (
                        <label key={choice} className="radio-row">
                          <input
                            type="radio"
                            name={`q-${idx}`}
                            checked={clarifyAnswers[idx] === choice}
                            onChange={() =>
                              setClarifyAnswers((prev) => ({ ...prev, [idx]: choice }))
                            }
                          />
                          <span>{choice}</span>
                        </label>
                      ))}
                    </div>
                  )}
                  <input
                    type="text"
                    className="form-input"
                    placeholder="Or type a custom answer…"
                    value={clarifyCustom[idx] || ''}
                    onChange={(e) =>
                      setClarifyCustom((prev) => ({ ...prev, [idx]: e.target.value }))
                    }
                    onKeyDown={(e) => e.key === 'Enter' && handleClarifySubmit()}
                  />
                </div>
              ))}

              {clarifyQa.length > 0 && (
                <div className="form-group">
                  <span className="form-label">Model explanations</span>
                  <div className="qa-list">
                    {clarifyQa.map((item, i) => (
                      <div key={i} className="qa-item">
                        <div className="qa-question">Q: {item.q}</div>
                        <div className="qa-answer">{item.a}</div>
                      </div>
                    ))}
                  </div>
                </div>
              )}

              <div className="form-group">
                <span className="form-label">Ask what this is while deciding</span>
                <div className="inline-input-row">
                  <input
                    type="text"
                    className="form-input"
                    placeholder="Ask the agent a question…"
                    value={clarifyQuestion}
                    onChange={(e) => setClarifyQuestion(e.target.value)}
                    onKeyDown={(e) => e.key === 'Enter' && handleAskClarify()}
                  />
                  <button
                    type="button"
                    className="btn btn-secondary"
                    onClick={handleAskClarify}
                    disabled={askingClarify || !clarifyQuestion.trim()}
                  >
                    {askingClarify ? 'Asking…' : 'Ask'}
                  </button>
                </div>
              </div>
            </div>

            <div className="modal-footer">
              <button type="button" className="btn btn-primary" onClick={handleClarifySubmit}>
                Submit
              </button>
            </div>
          </div>
        </div>
      )}

      {pendingSudo && (
        <div className="modal-backdrop">
          <div className="modal-card">
            <div className="modal-header">
              <div className="modal-title-row">
                <ShieldAlert size={17} className="text-warning" />
                <span>Sudo password required</span>
              </div>
              <span className="badge badge-mono">sudo</span>
            </div>

            <div className="modal-body">
              <div className="form-group">
                <span className="form-label">Command</span>
                <div className="code-inline-block">{pendingSudo.command}</div>
              </div>
              <div className="form-group">
                <span className="form-label">Password</span>
                <input
                  type="password"
                  className="form-input"
                  autoFocus
                  autoComplete="current-password"
                  placeholder="Sudo password"
                  value={sudoPassword}
                  onChange={(e) => setSudoPassword(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && sudoPassword) {
                      onResolveSudo(sudoPassword);
                      setSudoPassword('');
                    } else if (e.key === 'Escape') {
                      onResolveSudo(null);
                    }
                  }}
                />
                <span className="form-hint">
                  Sent only to this Luna instance over your authenticated connection; not
                  stored.
                </span>
              </div>
            </div>

            <div className="modal-footer modal-footer-between">
              <button type="button" className="btn btn-secondary" onClick={() => onResolveSudo(null)}>
                Cancel
              </button>
              <button
                type="button"
                className="btn btn-primary"
                disabled={!sudoPassword}
                onClick={() => {
                  onResolveSudo(sudoPassword);
                  setSudoPassword('');
                }}
              >
                Run with sudo
              </button>
            </div>
          </div>
        </div>
      )}

          {!isLanding && (
            <Composer
              sessionId={sessionId}
              workspaceRoot={workspaceRoot}
              showWorkspacePicker={false}
              landingMode={false}
              provider={provider}
              model={model}
              accountLabel={accountLabel}
              mode={mode}
              reasoningEffort={reasoningEffort}
              contextTokens={contextTokens}
              contextWindow={contextWindow}
              queuedCount={queuedCount}
              turnRunning={turnRunning}
              workers={workers}
              skills={skills}
              pluginCommands={pluginCommands}
              composerPrefill={composerPrefill}
              onClearComposerPrefill={onClearComposerPrefill}
              pendingCapture={pendingBrowserCapture}
              onConsumePendingCapture={consumeBrowserCapture}
              onSend={onSendMessage}
              onSlashCommand={onSlashCommand}
              onInterrupt={onInterrupt}
              approvalsEnabled={approvalsEnabled}
              onSetApprovals={onSetApprovals}
              onChangeMode={onChangeMode}
              onChangeReasoning={onChangeReasoning}
              onOpenModelPicker={onOpenModelPicker}
              onOpenWorkspacePicker={onOpenWorkspacePicker}
              onOpenUsage={() => onOpenDrawer('usage')}
              onNotify={onNotify}
            />
          )}
        </div>

        {sessionId && sidePanelOpen && (
          <aside className="chat-side-pane">
            {onResizeSidePanel && !sidePanelWide && (
              <div
                className={`side-panel-resizer ${draggingSidePanel ? 'dragging' : ''}`}
                role="separator"
                aria-orientation="vertical"
                aria-label="Resize side panel"
                onMouseDown={() => setDraggingSidePanel(true)}
              />
            )}
            <SidePanel
              sessionId={sessionId}
              activeTab={sidePanelTab}
              onSelectTab={(t) => onSelectSidePanelTab?.(t)}
              openDocs={sidePanelDocs}
              activeDocId={activeSideDocId}
              onSelectDoc={(id) => onSelectSideDoc?.(id)}
              onCloseDoc={(id) => onCloseSideDoc?.(id)}
              wide={sidePanelWide}
              onToggleWide={() => onToggleSidePanelWide?.()}
              onClose={() => onToggleSidePanel?.()}
              onAttachBrowserCapture={(attachment) => setPendingBrowserCapture(attachment)}
              onSendBrowserCapture={(text, images) => onSendMessage(text, images)}
              artifacts={artifacts}
              onArtifactsChange={(items) => onArtifactsChange?.(items)}
              latestTodos={latestTodos}
              goal={goal}
              onGoalChange={(g) => onGoalChange?.(g)}
              workers={workers}
              contextTokens={contextTokens}
              contextWindow={contextWindow}
              runningTaskCount={subagentProgress ? Object.keys(subagentProgress).length : 0}
              isAgentWorking={turnRunning}
              activePlugin={activePlugin ?? null}
              theme={theme}
              onPluginUpdated={(updated) => onPluginUpdated?.(updated)}
              onEditPluginWithLuna={onEditPluginWithLuna}
              onSendToChat={(msg) => onSendMessage(msg)}
              onNotify={onNotify}
              onError={onError}
            />
          </aside>
        )}
      </div>
    </div>
  );
};
