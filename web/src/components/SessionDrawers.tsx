import React, { useState, useEffect, useCallback } from 'react';
import { api } from '../api';
import type { SubagentProgressSnapshot } from '../api';
import type {
  ArtifactInfo,
  GoalStatus,
  HeartbeatPayload,
  JobSummary,
  SubagentTaskRecord,
  TodoItem,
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
  Square,
  Play,
  Activity,
  Cpu,
  Plus,
  Download,
  ExternalLink,
  Copy,
  Image as ImageIcon,
} from 'lucide-react';

export type ActiveDrawerTab = 'todos' | 'checkpoints' | 'tasks' | 'usage' | 'artifacts' | null;

interface SessionDrawersProps {
  activeTab: ActiveDrawerTab;
  onClose: () => void;
  sessionId: string | null;
  todos: TodoItem[];
  onTodosChange: (items: TodoItem[]) => void;
  artifacts: ArtifactInfo[];
  onArtifactsChange: (items: ArtifactInfo[]) => void;
  goal: GoalStatus | null;
  onGoalChange: (goal: GoalStatus | null) => void;
  workers: Record<string, WorkerProfile>;
  contextTokens: number;
  contextWindow: number;
  onNotify: (msg: string) => void;
  onError: (msg: string) => void;
}

export const SessionDrawers: React.FC<SessionDrawersProps> = ({
  activeTab,
  onClose,
  sessionId,
  todos,
  onTodosChange,
  artifacts,
  onArtifactsChange,
  goal,
  onGoalChange,
  workers,
  contextTokens,
  contextWindow,
  onNotify,
  onError,
}) => {
  const [newTodoText, setNewTodoText] = useState('');

  const [turns, setTurns] = useState<TurnDiffItem[]>([]);
  const [expandedDiffs, setExpandedDiffs] = useState<Record<number, boolean>>({});
  const [confirmRewindSeq, setConfirmRewindSeq] = useState<number | null>(null);
  const [loadingCheckpoints, setLoadingCheckpoints] = useState(false);

  const [subagents, setSubagents] = useState<SubagentTaskRecord[]>([]);
  const [jobs, setJobs] = useState<JobSummary[]>([]);
  const [goalObjective, setGoalObjective] = useState('');
  const [goalMaxIter, setGoalMaxIter] = useState(10);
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

  const refreshTasks = useCallback(async () => {
    if (!sessionId) return;
    try {
      const res = await api.listTasks(sessionId);
      const subs = res.subagents || [];
      setSubagents(subs);
      setJobs(res.jobs || []);
      onGoalChange(res.goal || null);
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
  }, [sessionId, onGoalChange, onError]);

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
    if (activeTab === 'todos') {
      api.getTodos(sessionId).then((r) => onTodosChange(r.items || [])).catch(() => {});
    } else if (activeTab === 'checkpoints') {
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
    onTodosChange,
    onArtifactsChange,
    refreshCheckpoints,
    refreshTasks,
    refreshUsageAndHeartbeat,
    workers,
    workerName,
  ]);

  if (!activeTab) return null;

  const handleAddTodo = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!sessionId || !newTodoText.trim()) return;
    try {
      const res = await api.mutateTodo(sessionId, {
        action: 'add',
        text: newTodoText.trim(),
      });
      onTodosChange(res.items || []);
      setNewTodoText('');
    } catch (err) {
      onError(String(err));
    }
  };

  const handleCycleTodo = async (item: TodoItem) => {
    if (!sessionId) return;
    const nextStatus =
      item.status === 'pending'
        ? 'in_progress'
        : item.status === 'in_progress'
        ? 'done'
        : 'pending';
    try {
      const res = await api.mutateTodo(sessionId, {
        action: 'update',
        id: item.id,
        status: nextStatus,
      });
      onTodosChange(res.items || []);
    } catch (err) {
      onError(String(err));
    }
  };

  const handleRemoveTodo = async (id: number) => {
    if (!sessionId) return;
    try {
      const res = await api.mutateTodo(sessionId, { action: 'remove', id });
      onTodosChange(res.items || []);
    } catch (err) {
      onError(String(err));
    }
  };

  const handleClearDone = async () => {
    if (!sessionId) return;
    try {
      const res = await api.mutateTodo(sessionId, { action: 'clear_done' });
      onTodosChange(res.items || []);
    } catch (err) {
      onError(String(err));
    }
  };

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

  const handleStartGoal = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!sessionId || !goalObjective.trim()) return;
    try {
      const res = await api.manageGoal(
        sessionId,
        'start',
        goalObjective.trim(),
        goalMaxIter
      );
      if (res.goal) onGoalChange(res.goal);
      setGoalObjective('');
      onClose();
    } catch (err) {
      onError(String(err));
    }
  };

  const handleStopGoal = async () => {
    if (!sessionId) return;
    try {
      await api.manageGoal(sessionId, 'stop');
      onGoalChange(null);
      onNotify('Goal loop stop requested.');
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
    action: 'steer' | 'queue' | 'interrupt' | 'talk' | 'resume' | 'resume_full',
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
    todos: 'Session Checklist',
    checkpoints: 'File Changes & Rewind',
    tasks: 'Goal Loop, Subagents & Jobs',
    usage: 'Usage, Cost & System Health',
    artifacts: 'Screenshots & Images',
  };

  const ctxPct =
    contextWindow > 0 ? Math.min(100, Math.round((contextTokens / contextWindow) * 100)) : 0;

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

        <div className="drawer-body">
          {activeTab === 'todos' && (
            <div className="drawer-section">
              <form className="inline-row" onSubmit={handleAddTodo}>
                <input
                  type="text"
                  className="form-input flex-1"
                  placeholder="Add a task for this conversation…"
                  value={newTodoText}
                  onChange={(e) => setNewTodoText(e.target.value)}
                />
                <button type="submit" className="btn btn-primary" disabled={!newTodoText.trim()}>
                  <Plus size={14} />
                  <span>Add</span>
                </button>
              </form>

              {todos.length === 0 ? (
                <div className="empty-inline-flat">No tasks tracked in this session yet.</div>
              ) : (
                <div className="hairline-list">
                  {todos.map((item) => (
                    <div key={item.id} className="hairline-row">
                      <button
                        type="button"
                        className="todo-status-btn"
                        onClick={() => handleCycleTodo(item)}
                        title="Click to cycle status"
                      >
                        {item.status === 'done' ? (
                          <CheckCircle2 size={16} className="text-success" />
                        ) : item.status === 'in_progress' ? (
                          <PlayCircle size={16} className="text-accent" />
                        ) : (
                          <Circle size={16} className="text-muted" />
                        )}
                      </button>
                      <span
                        className={`todo-text ${item.status === 'done' ? 'todo-done' : ''}`}
                      >
                        {item.text}
                      </span>
                      <button
                        type="button"
                        className="icon-btn"
                        onClick={() => handleRemoveTodo(item.id)}
                        aria-label="Remove task"
                      >
                        <Trash2 size={13} />
                      </button>
                    </div>
                  ))}
                </div>
              )}

              {todos.some((t) => t.status === 'done') && (
                <div className="drawer-footer-action">
                  <button type="button" className="btn btn-secondary" onClick={handleClearDone}>
                    Clear completed
                  </button>
                </div>
              )}
            </div>
          )}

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
                                  {f.diff && <pre className="diff-view">{f.diff}</pre>}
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
              <div className="drawer-subhead">Autonomous Goal Loop</div>
              {goal && goal.running ? (
                <div className="goal-active-bar">
                  <div className="goal-active-info">
                    <span className="pulse-dot" />
                    <div>
                      <div className="goal-active-title">{goal.objective}</div>
                      <div className="goal-active-meta tabular-nums">
                        Iteration {goal.iteration} of {goal.max_iterations}
                      </div>
                    </div>
                  </div>
                  <button type="button" className="btn btn-danger btn-xs" onClick={handleStopGoal}>
                    <Square size={12} />
                    <span>Stop</span>
                  </button>
                </div>
              ) : (
                <form className="goal-form" onSubmit={handleStartGoal}>
                  <input
                    type="text"
                    className="form-input flex-1"
                    placeholder="Objective for autonomous multi-turn loop…"
                    value={goalObjective}
                    onChange={(e) => setGoalObjective(e.target.value)}
                  />
                  <input
                    type="number"
                    className="form-input goal-iter-input tabular-nums"
                    min={1}
                    max={50}
                    value={goalMaxIter}
                    onChange={(e) => setGoalMaxIter(Number(e.target.value) || 10)}
                    title="Max iterations"
                  />
                  <button
                    type="submit"
                    className="btn btn-primary"
                    disabled={!goalObjective.trim()}
                  >
                    <Play size={13} />
                    <span>Start</span>
                  </button>
                </form>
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
                <div className="hairline-list">
                  {subagents.map((s) => {
                    const st = formatSubagentStatus(s.status);
                    const isKilled = st.startsWith('failed: killed');
                    const isFinished =
                      !isKilled && (st.startsWith('completed') || st.startsWith('failed'));
                    const isActive = st === 'running' || st.startsWith('paused');
                    const message = subagentMessages[s.id] || '';
                    const busy = !!busySubagents[s.id];
                    return (
                      <div key={s.id} className="hairline-row">
                        <div className="hairline-row-main">
                          <div className="subagent-row-head">
                            {(() => {
                              const g = subagentStatusGlyph(st);
                              return (
                                <span className={`subagent-status-glyph ${g.cls}`} aria-hidden="true">
                                  {g.glyph}
                                </span>
                              );
                            })()}
                            <span className="hairline-row-title" title={s.goal}>
                              {s.goal}
                            </span>
                            <span
                              className={`subagent-status-word ${subagentStatusGlyph(st).cls}`}
                            >
                              {drawerStatusWord(st)}
                            </span>
                          </div>
                          <div className="hairline-row-meta">
                            {s.id} · {st}
                            {(() => {
                              const snap = subagentSnapshots[s.id];
                              if (!snap) return null;
                              const parts: string[] = [];
                              if (snap.activity_label?.trim()) parts.push(snap.activity_label);
                              if (snap.tools_started > 0 || snap.tools_finished > 0) {
                                parts.push(`tools ${snap.tools_finished}/${snap.tools_started}`);
                              }
                              if (snap.pending_messages > 0) {
                                parts.push(`+${snap.pending_messages} queued`);
                              }
                              if (snap.paused) parts.push('paused');
                              return parts.length ? ` · ${parts.join(' · ')}` : null;
                            })()}
                          </div>
                          {(isActive || isFinished) && sessionId && (
                            <div className="inline-row" style={{ marginTop: 6, gap: 6 }}>
                              <input
                                type="text"
                                className="form-input flex-1"
                                placeholder={
                                  isFinished
                                    ? 'Message to wake this agent…'
                                    : 'Message this agent…'
                                }
                                value={message}
                                disabled={busy}
                                onChange={(e) =>
                                  setSubagentMessages((prev) => ({
                                    ...prev,
                                    [s.id]: e.target.value,
                                  }))
                                }
                                onKeyDown={(e) => {
                                  if (e.key === 'Enter' && message.trim()) {
                                    e.preventDefault();
                                    void controlSubagent(
                                      s.id,
                                      isFinished ? 'talk' : 'steer',
                                      message.trim(),
                                    );
                                  }
                                }}
                              />
                              {isActive && (
                                <>
                                  <button
                                    type="button"
                                    className="btn btn-secondary btn-xs"
                                    disabled={busy || !message.trim()}
                                    onClick={() =>
                                      void controlSubagent(s.id, 'queue', message.trim())
                                    }
                                  >
                                    Queue
                                  </button>
                                  <button
                                    type="button"
                                    className="btn btn-secondary btn-xs"
                                    disabled={busy || !message.trim()}
                                    onClick={() =>
                                      void controlSubagent(s.id, 'interrupt', message.trim())
                                    }
                                  >
                                    Interrupt
                                  </button>
                                </>
                              )}
                              {isFinished && (
                                <button
                                  type="button"
                                  className="btn btn-primary btn-xs"
                                  disabled={busy || !message.trim()}
                                  onClick={() =>
                                    void controlSubagent(s.id, 'talk', message.trim())
                                  }
                                >
                                  Talk
                                </button>
                              )}
                              {(isFinished || st.startsWith('paused')) && (
                                <button
                                  type="button"
                                  className="btn btn-secondary btn-xs"
                                  disabled={busy}
                                  onClick={() => void controlSubagent(s.id, 'resume_full')}
                                >
                                  Resume
                                </button>
                              )}
                            </div>
                          )}
                        </div>
                        {st === 'running' && sessionId && (
                          <button
                            type="button"
                            className="btn btn-danger btn-xs"
                            onClick={() =>
                              api.killTask(sessionId, s.id, 'subagent').then(refreshTasks)
                            }
                          >
                            Stop
                          </button>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}

              <div className="drawer-subhead">
                Background Shell Jobs <span className="tabular-nums">({jobs.length})</span>
              </div>
              {jobs.length === 0 ? (
                <div className="empty-inline-flat">No background shell jobs.</div>
              ) : (
                <div className="hairline-list">
                  {jobs.map((j) => (
                    <div key={j.id} className="hairline-row">
                      <div className="hairline-row-main">
                        <div className="subagent-row-head">
                            <span className="hairline-row-title mono-text" title={j.command}>
                              {j.command}
                            </span>
                            <span
                              className={`subagent-status-word ${subagentStatusGlyph(j.status.trim().toLowerCase()).cls}`}
                            >
                              {drawerStatusWord(j.status)}
                            </span>
                          </div>
                          <div className="hairline-row-meta tabular-nums">
                            {j.elapsed_secs}s
                          </div>
                      </div>
                      {j.status === 'running' && sessionId && (
                        <button
                          type="button"
                          className="btn btn-danger btn-xs"
                          onClick={() =>
                            api.killTask(sessionId, j.id, 'job').then(refreshTasks)
                          }
                        >
                          Kill
                        </button>
                      )}
                    </div>
                  ))}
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
              <div className="drawer-subhead">
                <ImageIcon size={13} />
                <span>
                  Screenshots &amp; Images{' '}
                  <span className="tabular-nums">({artifacts.length})</span>
                </span>
              </div>
              <div className="empty-inline-hint">
                Everything this session captured or received. Shown here and inside the
                tool call that made it — never attached to a prompt automatically; the
                model fetches one on demand with <code>view_artifact</code>.
              </div>
              {loadingArtifacts && artifacts.length === 0 ? (
                <div className="empty-inline-flat">Loading artifacts…</div>
              ) : artifacts.length === 0 ? (
                <div className="empty-inline-flat">
                  No screenshots or images recorded in this session yet.
                </div>
              ) : (
                <div className="artifact-grid">
                  {artifacts.map((artifact) => {
                    const contentUrl = sessionId
                      ? api.artifactContentUrl(sessionId, artifact.id)
                      : '';
                    const dims =
                      artifact.width && artifact.height
                        ? `${artifact.width}×${artifact.height}`
                        : null;
                    return (
                      <div key={artifact.id} className="artifact-card">
                        <a
                          className="artifact-thumb-link"
                          href={contentUrl}
                          target="_blank"
                          rel="noreferrer"
                          title="Open full size"
                        >
                          <img
                            className="artifact-thumb"
                            src={contentUrl}
                            alt={artifact.label}
                            loading="lazy"
                          />
                        </a>
                        <div className="artifact-meta">
                          <div className="artifact-label" title={artifact.label}>
                            {artifact.label}
                          </div>
                          <div className="artifact-detail tabular-nums">
                            <span className="artifact-kind">
                              {artifact.kind === 'screenshot' ? 'Screenshot' : 'Image'}
                            </span>
                            {dims && <span> · {dims}</span>}
                            <span> · {formatArtifactSize(artifact.size_bytes)}</span>
                          </div>
                          <div className="artifact-detail">
                            {artifact.source}
                            {artifact.created_at && (
                              <span> · {formatArtifactDate(artifact.created_at)}</span>
                            )}
                          </div>
                          {artifact.path && (
                            <div className="artifact-path mono-text" title={artifact.path}>
                              {artifact.path}
                            </div>
                          )}
                          <div className="artifact-actions">
                            <a
                              className="btn btn-secondary btn-xs"
                              href={contentUrl}
                              target="_blank"
                              rel="noreferrer"
                            >
                              <ExternalLink size={12} />
                              <span>Open</span>
                            </a>
                            <a
                              className="btn btn-secondary btn-xs"
                              href={contentUrl}
                              download={artifact.label}
                            >
                              <Download size={12} />
                              <span>Download</span>
                            </a>
                            <button
                              type="button"
                              className="btn btn-secondary btn-xs"
                              onClick={() => handleCopyArtifactPath(artifact)}
                              title={
                                artifact.path
                                  ? 'Copy file path'
                                  : 'Copy artifact id (inline image, no file)'
                              }
                            >
                              <Copy size={12} />
                              <span>
                                {copiedArtifactId === artifact.id ? 'Copied' : 'Copy path'}
                              </span>
                            </button>
                            <button
                              type="button"
                              className="btn btn-danger btn-xs"
                              onClick={() => handleDeleteArtifact(artifact)}
                              title="Remove this record (the file itself stays on disk)"
                            >
                              <Trash2 size={12} />
                              <span>Remove</span>
                            </button>
                          </div>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </div>
      </div>
    </div>
  );
};
