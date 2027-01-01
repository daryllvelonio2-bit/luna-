import React, { useState, useEffect, useCallback, useRef } from 'react';
import { api } from '../api';
import type { SubagentProgressSnapshot } from '../api';
import type {
  ArtifactInfo,
  GoalStatus,
  HeartbeatPayload,
  JobSummary,
  SubagentTaskRecord,
  TokenHarborUsagePayload,
  TurnDiffItem,
  UsagePayload,
  WorkerProfile,
} from '../types';
import {
  X,
  CheckCircle2,
  Circle,
  PlayCircle,
  Trash2,
  RotateCcw,
  ChevronDown,
  ChevronRight,
  ChevronLeft,
  Play,
  Pause,
  Activity,
  Cpu,
  Plus,
  Download,
  ExternalLink,
  Copy,
  Check,
  Image as ImageIcon,
  Bot,
  ListChecks,
  LoaderCircle,
} from 'lucide-react';
import { useModalA11y } from '../hooks/useModalA11y';
import { TodoListCard, type TodoLine } from './ChatView';

export type ActiveDrawerTab = 'checkpoints' | 'tasks' | 'usage' | 'artifacts' | null;

/** Shared status pill (same tokens as ChatView's `StatusPill`). */
const DrawerStatusPill: React.FC<{ status: string }> = ({ status }) => {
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
    : st.startsWith('queued') ? 'Queued'
    : status;
  return <span className={`status-pill ${cls}`}>{label}</span>;
};

/** How often the Tasks panel refreshes running jobs and their output. */
const JOB_POLL_INTERVAL_MS = 2000;
/** Tail length requested from the job poll endpoint (lines). */
const JOB_LOG_TAIL_LINES = 200;

function isRunningJob(job: JobSummary): boolean {
  return job.status.trim().toLowerCase().startsWith('running');
}

const BgJobLog: React.FC<{ text: string }> = ({ text }) => {
  const ref = useRef<HTMLPreElement | null>(null);
  useEffect(() => {
    const el = ref.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [text]);
  const body = text.trim();
  return (
    <pre ref={ref} className={`bg-job-log${body ? '' : ' is-empty'}`}>
      {body ? text.trimEnd() : 'Waiting for output\u2026'}
    </pre>
  );
};

function statusDetail(status: SubagentTaskRecord['status']): { label: string; reply?: string; error?: string; finishedAt?: string; since?: string } {
  if (typeof status === 'string') return { label: status.toLowerCase() };
  if (status && typeof status === 'object') {
    const raw = status as Record<string, unknown>;
    if (typeof raw.status === 'string') return { label: (raw.status as string).toLowerCase() };
    const keys = Object.keys(raw);
    if (keys.length === 1) {
      const k = keys[0];
      const v = raw[k] as Record<string, unknown> | undefined;
      return {
        label: k.toLowerCase(),
        reply: typeof v?.reply === 'string' ? v.reply : undefined,
        error: typeof v?.error === 'string' ? v.error : undefined,
        finishedAt: typeof v?.finished_at === 'string' ? v.finished_at : undefined,
        since: typeof v?.since === 'string' ? v.since : undefined,
      };
    }
  }
  return { label: 'unknown' };
}

function fmtShortTime(iso?: string | null): string {
  if (!iso) return '';
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? '' : d.toLocaleString();
}

interface SessionDrawersProps {
  activeTab: ActiveDrawerTab;
  onClose: () => void;
  sessionId: string | null;
  artifacts: ArtifactInfo[];
  onArtifactsChange: (items: ArtifactInfo[]) => void;
  /** Latest `todo_list` snapshot for the persistent Tasks panel (item 112). */
  latestTodos?: TodoLine[];
  goal: GoalStatus | null;
  onGoalChange: (goal: GoalStatus | null) => void;
  workers: Record<string, WorkerProfile>;
  contextTokens: number;
  contextWindow: number;
  onNotify: (msg: string) => void;
  onError: (msg: string) => void;
  embedded?: boolean;
}

export const SessionDrawers: React.FC<SessionDrawersProps> = ({
  activeTab,
  onClose,
  sessionId,
  artifacts,
  onArtifactsChange,
  latestTodos = [],
  onGoalChange,
  workers,
  contextTokens,
  contextWindow,
  onNotify,
  onError,
  embedded = false,
}) => {

  const [turns, setTurns] = useState<TurnDiffItem[]>([]);
  const [expandedDiffs, setExpandedDiffs] = useState<Record<number, boolean>>({});
  const [confirmRewindSeq, setConfirmRewindSeq] = useState<number | null>(null);
  const [loadingCheckpoints, setLoadingCheckpoints] = useState(false);

  const [subagents, setSubagents] = useState<SubagentTaskRecord[]>([]);
  const [jobs, setJobs] = useState<JobSummary[]>([]);
  const [jobOutputs, setJobOutputs] = useState<Record<string, string>>({});
  const [showFinishedJobs, setShowFinishedJobs] = useState(false);
  const [workerName, setWorkerName] = useState('');
  const [workerTask, setWorkerTask] = useState('');

  const [usage, setUsage] = useState<UsagePayload | null>(null);
  const [tokenHarborUsage, setTokenHarborUsage] =
    useState<TokenHarborUsagePayload | null>(null);
  const [heartbeat, setHeartbeat] = useState<HeartbeatPayload | null>(null);
  const [loadingArtifacts, setLoadingArtifacts] = useState(false);
  const [copiedArtifactId, setCopiedArtifactId] = useState<string | null>(null);
  const [subagentMessages, setSubagentMessages] = useState<Record<string, string>>({});
  const [busySubagents, setBusySubagents] = useState<Record<string, boolean>>({});
  const [expandedSubagents, setExpandedSubagents] = useState<Record<string, boolean>>({});
  const [expandedJobs, setExpandedJobs] = useState<Record<string, boolean>>({});
  const [lightboxIndex, setLightboxIndex] = useState<number | null>(null);
  const lightboxRef = useModalA11y<HTMLDivElement>(lightboxIndex !== null, () => setLightboxIndex(null));
  const [subagentSnapshots, setSubagentSnapshots] = useState<
    Record<string, SubagentProgressSnapshot>
  >({});

  const refreshCheckpoints = useCallback(async () => {
    if (!sessionId) return;
    setLoadingCheckpoints(true);
    try {
      const res = await api.listCheckpoints(sessionId);
      setTurns(res.turns || []);
    } catch (e) {
      onError(String(e));
    } finally {
      setLoadingCheckpoints(false);
    }
  }, [sessionId, onError]);

  const refreshJobOutputs = useCallback(
    async (ids: string[]) => {
      if (!sessionId || ids.length === 0) return;
      const results = await Promise.all(
        ids.map(async (id) => {
          try {
            const r = await api.pollJob(sessionId, id, JOB_LOG_TAIL_LINES);
            return [id, r.output_tail] as const;
          } catch {
            return null;
          }
        }),
      );
      setJobOutputs((prev) => {
        const next = { ...prev };
        for (const item of results) {
          if (item) next[item[0]] = item[1];
        }
        return next;
      });
    },
    [sessionId],
  );

  const refreshTasks = useCallback(async () => {
    if (!sessionId) return;
    try {
      const res = await api.listTasks(sessionId);
      const subs = res.subagents || [];
      const nextJobs = res.jobs || [];
      setSubagents(subs);
      setJobs(nextJobs);
      onGoalChange(res.goal || null);
      void refreshJobOutputs(nextJobs.filter(isRunningJob).map((j) => j.id));
      // Best-effort live snapshots (activity/tools/pending/paused). Finished
      // agents retain controls, so this also answers after a leg ends; any
      // per-task failure just leaves that row without the extra line.
      const snaps = await Promise.all(
        subs.map(async (s) => {
          try {
            const r = await api.controlTask(sessionId, s.id, 'progress');
            return 'progress' in r && r.progress ? ([s.id, r.progress] as const) : null;
          } catch {
            return null;
          }
        }),
      );
      setSubagentSnapshots(
        Object.fromEntries(snaps.filter((x): x is readonly [string, SubagentProgressSnapshot] => x !== null)),
      );
    } catch (e) {
      onError(String(e));
    }
  }, [sessionId, onGoalChange, onError, refreshJobOutputs]);

  const hasRunningJobs = jobs.some(isRunningJob);
  useEffect(() => {
    if (activeTab !== 'tasks' || !sessionId || !hasRunningJobs) return;
    const timer = window.setInterval(() => {
      void refreshTasks();
    }, JOB_POLL_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [activeTab, sessionId, hasRunningJobs, refreshTasks]);

  const refreshUsageAndHeartbeat = useCallback(async () => {
    try {
      const [u, h] = await Promise.all([
        api.getUsage(sessionId),
        api.getHeartbeat(sessionId),
      ]);
      setUsage(u);
      setHeartbeat(h);
    } catch (e) {
      onError(String(e));
    }
    try {
      const th = await api.getTokenHarborUsage();
      setTokenHarborUsage(th && th.provider === 'tokenharbor' ? th : null);
    } catch {
      setTokenHarborUsage(null);
    }
  }, [sessionId, onError]);

  useEffect(() => {
    if (!activeTab) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [activeTab, onClose]);

  useEffect(() => {
    if (!activeTab || !sessionId) return;
    if (activeTab === 'checkpoints') {
      refreshCheckpoints();
    } else if (activeTab === 'tasks') {
      refreshTasks();
      const firstWorker = Object.keys(workers)[0] || '';
      if (!workerName && firstWorker) setWorkerName(firstWorker);
    } else if (activeTab === 'usage') {
      refreshUsageAndHeartbeat();
    } else if (activeTab === 'artifacts') {
      setLoadingArtifacts(true);
      api
        .listArtifacts(sessionId)
        .then(onArtifactsChange)
        .catch((e) => onError(String(e)))
        .finally(() => setLoadingArtifacts(false));
    }
  }, [
    activeTab,
    sessionId,
    onArtifactsChange,
    refreshCheckpoints,
    refreshTasks,
    refreshUsageAndHeartbeat,
    workers,
    workerName,
  ]);

  if (!activeTab) return null;

  const handleRewind = async (seq: number) => {
    if (!sessionId) return;
    try {
      const rep = await api.rewindCheckpoint(sessionId, seq);
      setConfirmRewindSeq(null);
      onNotify(
        `Rewound turn ${seq}: ${rep.restored.length} restored, ${rep.deleted.length} removed.`
      );
      refreshCheckpoints();
    } catch (err) {
      onError(String(err));
    }
  };

  const handleRunWorker = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!sessionId || !workerName || !workerTask.trim()) return;
    try {
      const res = await api.runWorker(sessionId, workerName, workerTask.trim());
      setWorkerTask('');
      onNotify(`Worker "${res.worker}" started (${res.model}).`);
      refreshTasks();
    } catch (err) {
      onError(String(err));
    }
  };

  const formatSubagentStatus = (status: SubagentTaskRecord['status']): string => {
    if (typeof status === 'string') return status.toLowerCase();
    if (status && typeof status === 'object') {
      const raw = status as Record<string, unknown>;
      if (typeof raw.status === 'string') return raw.status.toLowerCase();
      const keys = Object.keys(raw);
      if (keys.length === 1) return keys[0].toLowerCase();
    }
    return 'unknown';
  };

  // Canonical TUI status glyph/color (subagents.rs subagent_status_glyph):
  // running spinner coral, completed check green, paused pause yellow,
  // failed cross red, everything else hollow muted.
  const subagentStatusGlyph = (st: string): { glyph: string; cls: string } => {
    if (st === 'running') return { glyph: '\u280B', cls: 'is-running' };
    if (st.startsWith('completed')) return { glyph: '\u2713', cls: 'is-completed' };
    if (st.startsWith('paused')) return { glyph: '\u23F8', cls: 'is-paused' };
    if (st.startsWith('failed') || st.startsWith('error')) return { glyph: '\u2716', cls: 'is-failed' };
    return { glyph: '\u25CB', cls: 'is-other' };
  };

  // Drawer status word (subagents.rs drawer_status_word): title-case the
  // head word, keep any detail verbatim (`completed (exit 0)` stays).
  const drawerStatusWord = (raw: string): string => {
    const word = raw.trim();
    if (!word) return '\u2014';
    const m = word.match(/^([^\s(:]+)(.*)$/s);
    if (!m) return word;
    const head = m[1];
    const rest = m[2].trim();
    const detail = rest.replace(/^:\s*/, '');
    const titled: Record<string, string> = {
      running: 'Running',
      completed: 'Completed',
      paused: 'Paused',
      cancelled: 'Cancelled',
      stopped: 'Stopped',
      failed: 'Failed',
      killed: 'Killed',
      error: 'Error',
    };
    const label = titled[head.toLowerCase()];
    if (!label) return raw;
    if (!detail) return label;
    return detail.startsWith('(') ? `${label} ${detail}` : `${label}: ${detail}`;
  };

  const controlSubagent = async (
    taskId: string,
    action: 'steer' | 'queue' | 'interrupt' | 'talk' | 'resume' | 'resume_full' | 'pause',
    text?: string,
  ) => {
    if (!sessionId) return;
    setBusySubagents((prev) => ({ ...prev, [taskId]: true }));
    try {
      const res = await api.controlTask(sessionId, taskId, action, text);
      const outcome = 'outcome' in res ? res.outcome : null;
      if (!outcome) throw new Error('No outcome returned for that agent.');
      onNotify(`Subagent ${taskId}: ${outcome}`);
      if (text) {
        setSubagentMessages((prev) => ({ ...prev, [taskId]: '' }));
      }
      await refreshTasks();
    } catch (err) {
      onError(String(err));
    } finally {
      setBusySubagents((prev) => ({ ...prev, [taskId]: false }));
    }
  };

  const handleDeleteArtifact = async (artifact: ArtifactInfo) => {
    if (!sessionId) return;
    try {
      await api.deleteArtifact(sessionId, artifact.id);
      onArtifactsChange(artifacts.filter((a) => a.id !== artifact.id));
      onNotify(`Removed artifact "${artifact.label}" (the file itself stays on disk).`);
    } catch (err) {
      onError(String(err));
    }
  };

  const handleCopyArtifactPath = async (artifact: ArtifactInfo) => {
    const text = artifact.path || artifact.id;
    try {
      await navigator.clipboard.writeText(text);
      setCopiedArtifactId(artifact.id);
      window.setTimeout(() => setCopiedArtifactId(null), 1500);
    } catch {
      onError('Could not copy to the clipboard.');
    }
  };

  const formatArtifactSize = (bytes: number): string => {
    if (!bytes) return '—';
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  };

  const formatArtifactDate = (iso: string): string => {
    const date = new Date(iso);
    return Number.isNaN(date.getTime()) ? '' : date.toLocaleString();
  };

  const titles: Record<Exclude<ActiveDrawerTab, null>, string> = {
    checkpoints: 'File Changes & Rewind',
    tasks: 'Tasks, Subagents & Jobs',
    usage: 'Usage, Cost & System Health',
    artifacts: 'Screenshots & Images',
  };

  const runningJobs = jobs.filter(isRunningJob);
  const finishedJobs = jobs.filter((j) => !isRunningJob(j));

  const handleKillJob = async (jobId: string) => {
    if (!sessionId) return;
    try {
      await api.killTask(sessionId, jobId, 'job');
      await refreshTasks();
    } catch (err) {
      onError(String(err));
    }
  };

  const handleKillAllJobs = async () => {
    if (!sessionId || runningJobs.length === 0) return;
    try {
      await Promise.all(runningJobs.map((j) => api.killTask(sessionId, j.id, 'job')));
      await refreshTasks();
      onNotify(
        `Kill requested for ${runningJobs.length} running job${runningJobs.length === 1 ? '' : 's'}.`
      );
    } catch (err) {
      onError(String(err));
    }
  };

  const handleCopyJobLog = async (job: JobSummary) => {
    const text = jobOutputs[job.id] ?? '';
    try {
      await navigator.clipboard.writeText(text);
      onNotify(`Copied logs for ${job.command}.`);
    } catch {
      onError('Could not copy logs to the clipboard.');
    }
  };

  const toggleFinishedJob = (jobId: string) => {
    const nextOpen = !expandedJobs[jobId];
    setExpandedJobs((prev) => ({ ...prev, [jobId]: nextOpen }));
    if (nextOpen && sessionId) {
      void api
        .pollJob(sessionId, jobId, JOB_LOG_TAIL_LINES)
        .then((r) => setJobOutputs((prev) => ({ ...prev, [jobId]: r.output_tail })))
        .catch(() => {});
    }
  };

  const ctxPct =
    contextWindow > 0 ? Math.min(100, Math.round((contextTokens / contextWindow) * 100)) : 0;

  const drawerBody = (
        <div className={embedded ? 'drawer-body side-panel-drawer-body' : 'drawer-body'}>
          {activeTab === 'checkpoints' && (
            <div className="drawer-section">
              {loadingCheckpoints ? (
                <div className="empty-inline-flat">Loading checkpoints…</div>
              ) : turns.length === 0 ? (
                <div className="empty-inline-flat">
                  No file checkpoints recorded for this session yet.
                </div>
              ) : (
                <div className="hairline-list">
                  {[...turns].reverse().map((turn) => {
                    const open = Boolean(expandedDiffs[turn.seq]);
                    const changedFiles = turn.files.filter((f) => f.kind !== 'unchanged');
                    return (
                      <div key={turn.seq} className="checkpoint-row">
                        <div className="checkpoint-row-head">
                          <button
                            type="button"
                            className="checkpoint-toggle"
                            onClick={() =>
                              setExpandedDiffs((prev) => ({
                                ...prev,
                                [turn.seq]: !prev[turn.seq],
                              }))
                            }
                          >
                            {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                            <span className="checkpoint-seq">Turn #{turn.seq}</span>
                            <span className="checkpoint-prompt" title={turn.prompt || ''}>
                              {turn.prompt || 'Edit'}
                            </span>
                            <span className="checkpoint-stat tabular-nums">
                              {changedFiles.length} file{changedFiles.length === 1 ? '' : 's'}
                            </span>
                          </button>

                          {confirmRewindSeq === turn.seq ? (
                            <div className="inline-row">
                              <button
                                type="button"
                                className="btn btn-danger btn-xs"
                                onClick={() => handleRewind(turn.seq)}
                              >
                                Confirm rewind
                              </button>
                              <button
                                type="button"
                                className="btn btn-secondary btn-xs"
                                onClick={() => setConfirmRewindSeq(null)}
                              >
                                Cancel
                              </button>
                            </div>
                          ) : (
                            <button
                              type="button"
                              className="picker-action-chip"
                              onClick={() => setConfirmRewindSeq(turn.seq)}
                              title="Restore workspace files to before this turn"
                            >
                              <RotateCcw size={12} />
                              <span>Rewind</span>
                            </button>
                          )}
                        </div>

                        {open && (
                          <div className="checkpoint-diff-body">
                            {changedFiles.length === 0 ? (
                              <div className="empty-inline-flat">No net file changes.</div>
                            ) : (
                              changedFiles.map((f) => (
                                <div key={f.path} className="diff-file-block">
                                  <div className="diff-file-header">
                                    <span className="mono-text">{f.path}</span>
                                    <span className="tabular-nums text-muted">
                                      +{f.additions} -{f.deletions} ({f.kind})
                                    </span>
                                  </div>
                                  {f.diff && (
                                    <div className="diff-view-table" role="table" aria-label={`Diff for ${f.path}`}>
                                      {f.diff.split('\n').map((ln, li) => {
                                        const isAdd = ln.startsWith('+') && !ln.startsWith('+++');
                                        const isDel = ln.startsWith('-') && !ln.startsWith('---');
                                        const isHunk = ln.startsWith('@@') || ln.startsWith('diff ') || ln.startsWith('index ') || ln.startsWith('--- ') || ln.startsWith('+++ ');
                                        const cls = isAdd ? 'add' : isDel ? 'del' : isHunk ? 'hunk' : 'ctx';
                                        const sign = isAdd ? '+' : isDel ? '−' : ln.startsWith(' ') ? ' ' : '';
                                        const body = ln.startsWith('+') || ln.startsWith('-') || ln.startsWith(' ') ? ln.slice(1) : ln;
                                        return (
                                          <div key={li} className={`diff-row is-${cls}`} role="row">
                                            <span className="diff-sign" aria-hidden="true">{sign}</span>
                                            <span className="diff-code">{body || ' '}</span>
                                          </div>
                                        );
                                      })}
                                    </div>
                                  )}
                                </div>
                              ))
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

          {activeTab === 'tasks' && (
            <div className="drawer-section">
              <div className="drawer-subhead">
                <ListChecks size={13} aria-hidden="true" /> Plan
                {latestTodos.length > 0 && (
                  <span className="tabular-nums">
                    ({latestTodos.filter((r) => r.status === 'done').length}/{latestTodos.length})
                  </span>
                )}
              </div>
              {latestTodos.length === 0 ? (
                <div className="empty-inline-flat">No tasks tracked in this session yet.</div>
              ) : (
                <TodoListCard rows={latestTodos} />
              )}

              {Object.keys(workers).length > 0 && (
                <>
                  <div className="drawer-subhead">Run Named Worker</div>
                  <form className="goal-form" onSubmit={handleRunWorker}>
                    <select
                      className="form-input worker-select"
                      value={workerName}
                      onChange={(e) => setWorkerName(e.target.value)}
                    >
                      {Object.entries(workers).map(([name, w]) => (
                        <option key={name} value={name}>
                          /{name} ({w.model})
                        </option>
                      ))}
                    </select>
                    <input
                      type="text"
                      className="form-input flex-1"
                      placeholder="Task for worker (runs on session fork)…"
                      value={workerTask}
                      onChange={(e) => setWorkerTask(e.target.value)}
                    />
                    <button
                      type="submit"
                      className="btn btn-secondary"
                      disabled={!workerTask.trim()}
                    >
                      Run
                    </button>
                  </form>
                </>
              )}

              <div className="drawer-subhead">
                Delegated Subagents <span className="tabular-nums">({subagents.length})</span>
              </div>
              {subagents.length === 0 ? (
                <div className="empty-inline-flat">No subagents spawned in this session.</div>
              ) : (
                <div className="subagent-card-list">
                  {subagents.map((s) => {
                    const detail = statusDetail(s.status);
                    const st = detail.label;
                    const isKilled = st.startsWith('failed') && /killed/i.test(`${detail.error ?? ''} ${st}`);
                    const isFinished = !isKilled && (st.startsWith('completed') || st.startsWith('failed'));
                    const isActive = st === 'running' || st.startsWith('paused');
                    const isPaused = st.startsWith('paused');
                    const message = subagentMessages[s.id] || '';
                    const busy = !!busySubagents[s.id];
                    const snap = subagentSnapshots[s.id];
                    const expanded = Boolean(expandedSubagents[s.id]);
                    const resultText = detail.reply || detail.error || '';
                    return (
                      <div key={s.id} className={`subagent-drawer-card is-${st.split(/[\s(:]/)[0]}`}>
                        <button
                          type="button"
                          className="subagent-drawer-head"
                          onClick={() => setExpandedSubagents((p) => ({ ...p, [s.id]: !p[s.id] }))}
                          aria-expanded={expanded}
                        >
                          <span className="subagent-drawer-icon"><Bot size={14} /></span>
                          <span className="subagent-drawer-title" title={s.goal}>{s.goal}</span>
                          <DrawerStatusPill status={st} />
                          {expanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                        </button>
                        <div className="subagent-drawer-meta tabular-nums">
                          <span className="mono-text">{s.id}</span>
                          {s.started_at && <span> · started {fmtShortTime(s.started_at)}</span>}
                          {detail.finishedAt && <span> · finished {fmtShortTime(detail.finishedAt)}</span>}
                          {detail.since && <span> · paused since {fmtShortTime(detail.since)}</span>}
                          {snap && (
                            <>
                              {snap.tools_started > 0 || snap.tools_finished > 0 ? (
                                <span> · tools {snap.tools_finished}/{snap.tools_started}</span>
                              ) : null}
                              {snap.pending_messages > 0 ? <span> · +{snap.pending_messages} queued</span> : null}
                              {snap.paused ? <span> · paused</span> : null}
                              {snap.last_activity_at ? <span> · last {fmtShortTime(snap.last_activity_at)}</span> : null}
                            </>
                          )}
                        </div>
                        {snap?.activity_label?.trim() && (
                          <div className="subagent-drawer-activity" title={snap.activity_label}>{snap.activity_label}</div>
                        )}
                        {expanded && (
                          <div className="subagent-drawer-body">
                            <div className="subagent-detail-grid tabular-nums">
                              <span>id <b className="mono-text">{s.id}</b></span>
                              <span>status <b>{st}</b></span>
                              {snap && <span>tools <b>{snap.tools_finished}/{snap.tools_started}</b></span>}
                              {snap && <span>queued <b>{snap.pending_messages}</b></span>}
                              {s.started_at && <span>started <b>{fmtShortTime(s.started_at)}</b></span>}
                              {detail.finishedAt && <span>finished <b>{fmtShortTime(detail.finishedAt)}</b></span>}
                              {s.parent_session && <span>parent <b className="mono-text">{s.parent_session}</b></span>}
                            </div>
                            {s.goal && <div className="subagent-drawer-goal" title={s.goal}>{s.goal}</div>}
                            {resultText && (
                              <pre className="subagent-drawer-result">{resultText}</pre>
                            )}
                            {(isActive || isFinished) && sessionId && (
                              <div className="inline-row" style={{ marginTop: 6, gap: 6 }}>
                                <input
                                  type="text"
                                  className="form-input flex-1"
                                  placeholder={isFinished ? 'Message to wake this agent…' : 'Message this agent…'}
                                  value={message}
                                  disabled={busy}
                                  onChange={(e) => setSubagentMessages((prev) => ({ ...prev, [s.id]: e.target.value }))}
                                  onKeyDown={(e) => {
                                    if (e.key === 'Enter' && message.trim()) {
                                      e.preventDefault();
                                      void controlSubagent(s.id, isFinished ? 'talk' : 'steer', message.trim());
                                    }
                                  }}
                                />
                                {isActive && !isPaused && (
                                  <>
                                    <button type="button" className="btn btn-secondary btn-xs" disabled={busy || !message.trim()}
                                      onClick={() => void controlSubagent(s.id, 'queue', message.trim())}>Queue</button>
                                    <button type="button" className="btn btn-secondary btn-xs" disabled={busy || !message.trim()}
                                      onClick={() => void controlSubagent(s.id, 'interrupt', message.trim())}>Interrupt</button>
                                  </>
                                )}
                                {isFinished && (
                                  <button type="button" className="btn btn-primary btn-xs" disabled={busy || !message.trim()}
                                    onClick={() => void controlSubagent(s.id, 'talk', message.trim())}>Talk</button>
                                )}
                                {(isFinished || isPaused) && (
                                  <button type="button" className="btn btn-secondary btn-xs" disabled={busy}
                                    onClick={() => void controlSubagent(s.id, 'resume_full')}>Resume</button>
                                )}
                              </div>
                            )}
                            <div className="subagent-drawer-actions">
                              {st === 'running' && sessionId && (
                                <>
                                  <button type="button" className="btn btn-secondary btn-xs" disabled={busy}
                                    onClick={() => void controlSubagent(s.id, 'pause')}>
                                    <Pause size={11} /><span>Pause</span>
                                  </button>
                                  <button type="button" className="btn btn-danger btn-xs"
                                    onClick={() => { void api.killTask(sessionId, s.id, 'subagent').then(refreshTasks).catch((e) => onError(String(e))); }}>
                                    Stop
                                  </button>
                                </>
                              )}
                              {isPaused && sessionId && (
                                <button type="button" className="btn btn-secondary btn-xs" disabled={busy}
                                  onClick={() => void controlSubagent(s.id, 'resume')}>
                                  <Play size={11} /><span>Resume</span>
                                </button>
                              )}
                              {(isActive || isFinished) && (
                                <button type="button" className="btn btn-secondary btn-xs" disabled={busy || !message.trim()}
                                  onClick={() => void controlSubagent(s.id, isFinished ? 'talk' : 'steer', message.trim())}>
                                  Message
                                </button>
                              )}
                            </div>
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}

              <div className="bg-jobs-head">
                <div className="drawer-subhead bg-jobs-title">
                  Background Jobs
                  {runningJobs.length > 0 && (
                    <span className="bg-jobs-count tabular-nums">
                      {runningJobs.length} running
                    </span>
                  )}
                </div>
                <div className="bg-jobs-head-actions">
                  <button
                    type="button"
                    className="bg-jobs-link"
                    disabled={runningJobs.length === 0}
                    onClick={() => void handleKillAllJobs()}
                  >
                    Kill all
                  </button>
                  <button
                    type="button"
                    className="bg-jobs-link"
                    disabled={finishedJobs.length === 0}
                    onClick={() => setShowFinishedJobs((v) => !v)}
                  >
                    {showFinishedJobs ? 'Hide finished' : 'View all'}
                  </button>
                </div>
              </div>

              {runningJobs.length === 0 ? (
                <div className="empty-inline-flat">No running background shell jobs.</div>
              ) : (
                <div className="bg-jobs-list">
                  {runningJobs.map((j) => (
                    <div key={j.id} className="bg-job-card">
                      <div className="bg-job-line">
                        <span className="bg-job-status">
                          <span className="bg-job-dot" aria-hidden="true" />
                          Running
                        </span>
                        <code className="bg-job-cmd" title={j.command}>
                          {j.command}
                        </code>
                        <span className="bg-job-elapsed tabular-nums">{j.elapsed_secs}s</span>
                        <div className="bg-job-actions">
                          <button
                            type="button"
                            className="bg-job-action"
                            onClick={() => void handleCopyJobLog(j)}
                          >
                            <Copy size={12} aria-hidden="true" />
                            <span>Copy logs</span>
                          </button>
                          <button
                            type="button"
                            className="bg-job-action is-kill"
                            onClick={() => void handleKillJob(j.id)}
                          >
                            <Trash2 size={12} aria-hidden="true" />
                            <span>Kill</span>
                          </button>
                        </div>
                      </div>
                      <BgJobLog text={jobOutputs[j.id] ?? ''} />
                    </div>
                  ))}
                </div>
              )}

              {finishedJobs.length > 0 && (
                <div className="bg-jobs-finished">
                  <button
                    type="button"
                    className="bg-jobs-finished-toggle"
                    aria-expanded={showFinishedJobs}
                    onClick={() => setShowFinishedJobs((v) => !v)}
                  >
                    {showFinishedJobs ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                    <span>
                      Finished Jobs <span className="tabular-nums">({finishedJobs.length})</span>
                    </span>
                  </button>
                  {showFinishedJobs && (
                    <div className="bg-job-finished-list">
                      {finishedJobs.map((j) => {
                        const open = Boolean(expandedJobs[j.id]);
                        return (
                          <div key={j.id} className="bg-job-finished-card">
                            <button
                              type="button"
                              className="bg-job-finished-head"
                              onClick={() => toggleFinishedJob(j.id)}
                              aria-expanded={open}
                            >
                              {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                              <span className="bg-job-finished-cmd" title={j.command}>
                                {j.command}
                              </span>
                              <span className="bg-job-finished-meta tabular-nums">
                                {j.elapsed_secs}s
                              </span>
                              <DrawerStatusPill status={j.status} />
                            </button>
                            {open && (
                              <BgJobLog text={jobOutputs[j.id] ?? ''} />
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

          {activeTab === 'usage' && (
            <div className="drawer-section">
              <div className="drawer-subhead">
                <Cpu size={13} />
                <span>Context Window</span>
              </div>
              <div className="context-meter-bar">
                <div className="context-meter-fill" style={{ width: `${ctxPct}%` }} />
              </div>
              <div className="context-meter-caption tabular-nums">
                {contextTokens.toLocaleString()} / {contextWindow.toLocaleString()} tokens ({ctxPct}%)
              </div>

              {tokenHarborUsage && tokenHarborUsage.accounts.length > 0 && (
                <>
                  <div className="drawer-subhead">TokenHarbor Allowance (pooled)</div>
                  <div className="context-meter-caption tabular-nums">
                    {Math.round(tokenHarborUsage.freeUsedPct)}% used ·{' '}
                    {tokenHarborUsage.availableCount}/{tokenHarborUsage.distinctKeys} accts left
                    {tokenHarborUsage.incomplete ? ' · partial (some checks failed)' : ''}
                  </div>
                  {tokenHarborUsage.accounts.map((acct) => (
                    <div className="th-account-row" key={acct.credentialId}>
                      <div className="metric-item">
                        <span className="metric-label">{acct.label}</span>
                        <span className="metric-val tabular-nums">
                          {Math.round(acct.usedPct)}% used
                          {acct.exhausted
                            ? ' · exhausted'
                            : acct.resetAt
                              ? ` · resets ${new Date(acct.resetAt).toLocaleDateString()}`
                              : ''}
                        </span>
                      </div>
                      <div className="th-account-bar">
                        <div
                          className="th-account-bar-fill"
                          style={{ width: `${Math.max(0, Math.min(100, acct.usedPct))}%` }}
                        />
                      </div>
                    </div>
                  ))}
                </>
              )}

              {usage && (
                <>
                  <div className="drawer-subhead">Session Usage</div>
                  {usage.session ? (
                    <div className="metrics-grid tabular-nums">
                      <div className="metric-item">
                        <span className="metric-label">Turns</span>
                        <span className="metric-val">{usage.session.turns}</span>
                      </div>
                      <div className="metric-item">
                        <span className="metric-label">Input / Cached</span>
                        <span className="metric-val">
                          {usage.session.prompt_tokens.toLocaleString()} /{' '}
                          {usage.session.cached_tokens.toLocaleString()}
                        </span>
                      </div>
                      <div className="metric-item">
                        <span className="metric-label">Output</span>
                        <span className="metric-val">
                          {usage.session.completion_tokens.toLocaleString()}
                        </span>
                      </div>
                      <div className="metric-item">
                        <span className="metric-label">Est. Cost</span>
                        <span className="metric-val">
                          {usage.session.unpriced_turns === usage.session.turns &&
                          usage.session.turns > 0
                            ? 'Unpriced'
                            : `$${usage.session.cost_usd.toFixed(4)}`}
                        </span>
                      </div>
                    </div>
                  ) : (
                    <div className="empty-inline-flat">No turns recorded yet.</div>
                  )}

                  <div className="drawer-subhead">All-Time Ledger</div>
                  <div className="metrics-grid tabular-nums">
                    <div className="metric-item">
                      <span className="metric-label">Total Turns</span>
                      <span className="metric-val">{usage.global.turns}</span>
                    </div>
                    <div className="metric-item">
                      <span className="metric-label">Total Tokens</span>
                      <span className="metric-val">
                        {usage.global.total_tokens.toLocaleString()}
                      </span>
                    </div>
                    <div className="metric-item">
                      <span className="metric-label">Total Cost</span>
                      <span className="metric-val">${usage.global.cost_usd.toFixed(4)}</span>
                    </div>
                  </div>
                </>
              )}

              {heartbeat && (
                <>
                  <div className="drawer-subhead">
                    <Activity size={13} />
                    <span>System Heartbeat</span>
                  </div>
                  <div className="metrics-grid tabular-nums">
                    <div className="metric-item">
                      <span className="metric-label">PID / Memory</span>
                      <span className="metric-val">
                        {heartbeat.pid}
                        {heartbeat.rss_mb ? ` · ${heartbeat.rss_mb.toFixed(1)} MB` : ''}
                      </span>
                    </div>
                    <div className="metric-item">
                      <span className="metric-label">Git</span>
                      <span className="metric-val">
                        {heartbeat.git
                          ? `${heartbeat.git.branch} (${heartbeat.git.dirty} modified)`
                          : 'Non-git'}
                      </span>
                    </div>
                    <div className="metric-item">
                      <span className="metric-label">Tools / Skills / MCP</span>
                      <span className="metric-val">
                        {heartbeat.tools_count} / {heartbeat.skills_count} /{' '}
                        {heartbeat.mcp_servers_count}
                      </span>
                    </div>
                  </div>
                </>
              )}
            </div>
          )}

          {activeTab === 'artifacts' && (
            <div className="drawer-section">
              <div className="artifacts-head-row">
                <span className="drawer-subhead artifacts-head-title">
                  <ImageIcon size={13} />
                  <span>
                    Screenshots &amp; Images{' '}
                    <span className="tabular-nums">({artifacts.length})</span>
                  </span>
                </span>
                <span className="artifacts-head-hint">
                  Never auto-sent; fetch with <code>view_artifact</code>
                </span>
              </div>
              {loadingArtifacts && artifacts.length === 0 ? (
                <div className="empty-inline-flat">Loading artifacts…</div>
              ) : artifacts.length === 0 ? (
                <div className="empty-inline-flat">
                  No screenshots or images recorded in this session yet.
                </div>
              ) : (
                <div className="artifact-grid artifact-grid-compact">
                  {artifacts.map((artifact, idx) => {
                    const contentUrl = sessionId
                      ? api.artifactContentUrl(sessionId, artifact.id)
                      : '';
                    const dims =
                      artifact.width && artifact.height
                        ? `${artifact.width}×${artifact.height}`
                        : null;
                    return (
                      <div key={artifact.id} className="artifact-card artifact-card-compact">
                        <div className="artifact-thumb-zone">
                          <img
                            className="artifact-thumb artifact-thumb-compact"
                            src={contentUrl}
                            alt={artifact.label}
                            loading="lazy"
                            onClick={() => setLightboxIndex(idx)}
                            title={artifact.label}
                          />
                          <span className="artifact-name-chip" title={artifact.label}>{artifact.label}</span>
                          <div className="artifact-thumb-actions">
                            <button type="button" className="artifact-icon-btn" title="View"
                              aria-label={`View ${artifact.label}`} onClick={() => setLightboxIndex(idx)}>
                              <ImageIcon size={13} />
                            </button>
                            <a className="artifact-icon-btn" href={contentUrl} target="_blank" rel="noreferrer"
                              title="Open in new tab" aria-label={`Open ${artifact.label} in new tab`}>
                              <ExternalLink size={13} />
                            </a>
                            <a className="artifact-icon-btn" href={contentUrl} download={artifact.label}
                              title="Download" aria-label={`Download ${artifact.label}`}>
                              <Download size={13} />
                            </a>
                            <button type="button" className="artifact-icon-btn"
                              onClick={() => handleCopyArtifactPath(artifact)}
                              title={artifact.path ? 'Copy file path' : 'Copy artifact id (inline image, no file)'}
                              aria-label={`Copy path for ${artifact.label}`}>
                              {copiedArtifactId === artifact.id ? <Check size={13} /> : <Copy size={13} />}
                            </button>
                            <button type="button" className="artifact-icon-btn is-danger"
                              onClick={() => handleDeleteArtifact(artifact)}
                              title="Remove this record (the file itself stays on disk)"
                              aria-label={`Remove ${artifact.label}`}>
                              <Trash2 size={13} />
                            </button>
                          </div>
                        </div>
                        <div className="artifact-meta artifact-meta-compact" title={artifact.path ?? artifact.label}>
                          <span className="artifact-meta-label" title={artifact.label}>{artifact.label}</span>
                          <span className="artifact-meta-detail tabular-nums">
                            {artifact.kind === 'screenshot' ? 'Screenshot' : 'Image'}
                            {dims && <> · {dims}</>}
                            <> · {formatArtifactSize(artifact.size_bytes)}</>
                            {artifact.created_at && <> · {formatArtifactDate(artifact.created_at)}</>}
                          </span>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
              {lightboxIndex !== null && artifacts[lightboxIndex] && (
                <div className="artifact-lightbox-backdrop" onClick={() => setLightboxIndex(null)}>
                  <div
                    ref={lightboxRef}
                    className="artifact-lightbox"
                    role="dialog"
                    aria-modal="true"
                    aria-label={artifacts[lightboxIndex].label}
                    tabIndex={-1}
                    onClick={(e) => e.stopPropagation()}
                  >
                    <div className="artifact-lightbox-toolbar">
                      <button type="button" className="artifact-icon-btn" aria-label="Previous image"
                        onClick={() => setLightboxIndex((i) => (i === null ? null : (i - 1 + artifacts.length) % artifacts.length))}>
                        <ChevronLeft size={16} />
                      </button>
                      <span className="artifact-lightbox-count tabular-nums">
                        {(lightboxIndex ?? 0) + 1} / {artifacts.length}
                      </span>
                      <button type="button" className="artifact-icon-btn" aria-label="Next image"
                        onClick={() => setLightboxIndex((i) => (i === null ? null : (i + 1) % artifacts.length))}>
                        <ChevronRight size={16} />
                      </button>
                      <span className="artifact-lightbox-spacer" />
                      <a
                        className="artifact-icon-btn"
                        href={sessionId ? api.artifactContentUrl(sessionId, artifacts[lightboxIndex].id) : ''}
                        target="_blank"
                        rel="noreferrer"
                        title="Open in new tab"
                        aria-label="Open in new tab"
                      >
                        <ExternalLink size={15} />
                      </a>
                      <button type="button" className="artifact-icon-btn" aria-label="Close"
                        onClick={() => setLightboxIndex(null)}>
                        <X size={16} />
                      </button>
                    </div>
                    <img
                      className="artifact-lightbox-img"
                      src={sessionId ? api.artifactContentUrl(sessionId, artifacts[lightboxIndex].id) : ''}
                      alt={artifacts[lightboxIndex].label}
                    />
                    <div className="artifact-lightbox-footer tabular-nums">
                      <span className="artifact-lightbox-label" title={artifacts[lightboxIndex].label}>
                        {artifacts[lightboxIndex].label}
                      </span>
                      {artifacts[lightboxIndex].width && artifacts[lightboxIndex].height ? (
                        <span> · {artifacts[lightboxIndex].width}×{artifacts[lightboxIndex].height}</span>
                      ) : null}
                      <span> · {formatArtifactSize(artifacts[lightboxIndex].size_bytes)}</span>
                      {artifacts[lightboxIndex].path ? (
                        <span className="artifact-lightbox-path mono-text" title={artifacts[lightboxIndex].path}>
                          {' '}· {artifacts[lightboxIndex].path}
                        </span>
                      ) : null}
                    </div>
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
  );

  if (embedded) {
    return drawerBody;
  }

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="drawer-panel"
        role="dialog"
        aria-modal="true"
        aria-label={titles[activeTab]}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="drawer-header">
          <span className="modal-title">{titles[activeTab]}</span>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
            <X size={16} />
          </button>
        </div>
        {drawerBody}
      </div>
    </div>
  );
};
