import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { MessageSquare, RefreshCw, Send, X } from 'lucide-react';
import { SidebarToggleIcon } from './SidebarToggleIcon';
import { api } from '../api';
import type { TeamDetailPayload, TeamManifest } from '../types';

interface TeamViewProps {
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
  /** Open a member's normal chat session (same surface as any session). */
  onOpenMemberChat?: (sessionId: string) => void;
}

export const TeamView: React.FC<TeamViewProps> = ({ sidebarOpen, onToggleSidebar, onOpenMemberChat }) => {
  const [teams, setTeams] = useState<TeamManifest[]>([]);
  const [selectedTeam, setSelectedTeam] = useState<string>('');
  const [detail, setDetail] = useState<TeamDetailPayload | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [orchInput, setOrchInput] = useState('');
  const [sendingOrch, setSendingOrch] = useState(false);

  const [drawerOpen, setDrawerOpen] = useState(false);
  const [drawerTab, setDrawerTab] = useState<'messages' | 'board'>('messages');
  const [boardDraft, setBoardDraft] = useState('');

  const loadTeams = useCallback(async () => {
    try {
      const res = await api.listTeams();
      setTeams(res.teams);
      if (!selectedTeam && res.teams.length > 0) {
        setSelectedTeam(res.teams[0].name);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to load teams');
    }
  }, [selectedTeam]);

  const loadDetail = useCallback(async (name: string) => {
    if (!name) return;
    setLoading(true);
    try {
      const res = await api.getTeam(name);
      setDetail(res);
      setBoardDraft((prev) => (prev ? prev : res.board));
      setError(null);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to load team');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadTeams();
  }, [loadTeams]);

  useEffect(() => {
    if (!selectedTeam) return;
    void loadDetail(selectedTeam);
    const id = window.setInterval(() => {
      void loadDetail(selectedTeam);
    }, 2000);
    return () => window.clearInterval(id);
  }, [selectedTeam, loadDetail]);

  const orchestrator = useMemo(() => {
    if (!detail) return null;
    return detail.states.find((m) => m.is_orchestrator) || detail.states[0] || null;
  }, [detail]);

  const handleSendOrchestrator = async (e: React.FormEvent) => {
    e.preventDefault();
    const prompt = orchInput.trim();
    if (!prompt || !selectedTeam || sendingOrch) return;
    setSendingOrch(true);
    try {
      const orch = detail?.states.find((m) => m.is_orchestrator) || detail?.states[0];
      if (orch) {
        await api.sendMessage(orch.session_id, prompt);
      } else {
        await api.sendTeamOrchestrator(selectedTeam, prompt);
      }
      setOrchInput('');
      await loadDetail(selectedTeam);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to message orchestrator');
    } finally {
      setSendingOrch(false);
    }
  };

  const handleSaveBoard = async () => {
    if (!selectedTeam) return;
    try {
      const res = await api.saveTeamBoard(selectedTeam, boardDraft);
      setDetail((prev) => (prev ? { ...prev, board: res.board } : prev));
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to save BOARD.md');
    }
  };

  return (
    <div className="team-view">

      {error && <div className="team-error">{error}</div>}

      {teams.length === 0 ? (
        <div className="team-empty">
          <div className="team-empty-title">No teams registered yet</div>
          <div className="team-empty-sub">
            In chat, run <code>/team</code> to create a job-based team space, then launch via{' '}
            <code>luna team &lt;name&gt;</code> or return here.
          </div>
        </div>
      ) : (
        <div className="team-stage">
          <div className="team-grid">
            {(detail?.states ?? []).map((member) => (
              <button
                key={member.name}
                type="button"
                className={`team-card ${member.is_orchestrator ? 'orchestrator' : ''} status-${member.status}`}
                onClick={() => onOpenMemberChat?.(member.session_id)}
              >
                <div className="team-card-head">
                  <span className="team-card-badge">
                    {member.is_orchestrator ? 'ORCHESTRATOR' : 'MEMBER'}
                  </span>
                  <span className={`team-card-status status-${member.status}`}>
                    {member.status.toUpperCase()}
                  </span>
                </div>
                <div className="team-card-name">
                  {member.name}
                  {member.unread_count > 0 && (
                    <span className="team-card-unread">{member.unread_count} unread</span>
                  )}
                </div>
                <div className="team-card-role">
                  {member.role} — {member.job}
                </div>
                <div className="team-card-model">
                  {member.provider || 'default'}/{member.model || 'default'} ·{' '}
                  {member.reasoning_effort || 'high'}
                </div>
                <div className="team-card-io">
                  <div className="team-card-io-row">
                    <span>CALL</span>
                    <code>{member.latest_tool_call || '— none yet'}</code>
                  </div>
                  <div className="team-card-io-row">
                    <span>RES</span>
                    <code>{member.latest_tool_result || '— none yet'}</code>
                  </div>
                </div>
              </button>
            ))}
          </div>

          <form className="team-orch-composer" onSubmit={handleSendOrchestrator}>
            {!sidebarOpen && (
              <button
                type="button"
                className="team-icon-btn"
                onClick={onToggleSidebar}
                title="Open sidebar"
              >
                <SidebarToggleIcon side="left" open={false} size={16} />
              </button>
            )}
            {teams.length > 0 && (
              <select
                className="team-select"
                value={selectedTeam}
                onChange={(e) => {
                  setSelectedTeam(e.target.value);
                  setBoardDraft('');
                }}
                title="Team"
              >
                {teams.map((t) => (
                  <option key={t.name} value={t.name}>
                    {t.name}
                  </option>
                ))}
              </select>
            )}
            <input
              type="text"
              value={orchInput}
              onChange={(e) => setOrchInput(e.target.value)}
              placeholder={`Message ${orchestrator?.name || 'orchestrator'}...`}
              disabled={sendingOrch}
            />
            <button type="submit" className="team-send-btn" disabled={sendingOrch}>
              <Send size={14} />
            </button>
            <button
              type="button"
              className={`team-btn ${drawerOpen ? 'active' : ''}`}
              onClick={() => setDrawerOpen((v) => !v)}
              title="Log / Board"
            >
              <MessageSquare size={13} />
            </button>
            <button
              type="button"
              className="team-icon-btn"
              onClick={() => {
                void loadTeams();
                if (selectedTeam) void loadDetail(selectedTeam);
              }}
              title="Refresh"
            >
              <RefreshCw size={14} className={loading ? 'spin' : ''} />
            </button>
          </form>
        </div>
      )}

      {drawerOpen && detail && (
        <aside className="team-drawer">
          <div className="team-drawer-head">
            <div className="team-drawer-tabs">
              <button
                type="button"
                className={drawerTab === 'messages' ? 'active' : ''}
                onClick={() => setDrawerTab('messages')}
              >
                Messages ({detail.messages.length})
              </button>
              <button
                type="button"
                className={drawerTab === 'board' ? 'active' : ''}
                onClick={() => {
                  setDrawerTab('board');
                  setBoardDraft(detail.board);
                }}
              >
                BOARD.md
              </button>
            </div>
            <button
              type="button"
              className="team-icon-btn"
              onClick={() => setDrawerOpen(false)}
            >
              <X size={14} />
            </button>
          </div>
          {drawerTab === 'messages' ? (
            <div className="team-drawer-log">
              {detail.messages.length === 0 ? (
                <div className="team-empty-sub">No teammate messages yet.</div>
              ) : (
                detail.messages.map((m) => (
                  <div key={m.id} className="team-log-row">
                    <div className="team-log-meta">
                      <span>[{m.kind}]</span> {m.from} → {m.to}
                    </div>
                    <div className="team-log-body">{m.body}</div>
                  </div>
                ))
              )}
            </div>
          ) : (
            <div className="team-drawer-board">
              <textarea
                value={boardDraft}
                onChange={(e) => setBoardDraft(e.target.value)}
              />
              <button type="button" className="team-btn" onClick={handleSaveBoard}>
                Save BOARD.md
              </button>
            </div>
          )}
        </aside>
      )}
    </div>
  );
};
