import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { ArrowLeft, MessageSquare, PanelLeft, RefreshCw, Send, X } from 'lucide-react';
import { api } from '../api';
import type { TeamDetailPayload, TeamManifest, TeamMemberState } from '../types';

interface TeamViewProps {
  sidebarOpen: boolean;
  onToggleSidebar: () => void;
}

export const TeamView: React.FC<TeamViewProps> = ({ sidebarOpen, onToggleSidebar }) => {
  const [teams, setTeams] = useState<TeamManifest[]>([]);
  const [selectedTeam, setSelectedTeam] = useState<string>('');
  const [detail, setDetail] = useState<TeamDetailPayload | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [orchInput, setOrchInput] = useState('');
  const [sendingOrch, setSendingOrch] = useState(false);

  const [activeMember, setActiveMember] = useState<TeamMemberState | null>(null);
  const [memberMessages, setMemberMessages] = useState<Array<{ role: string; content: string }>>(
    [],
  );
  const [memberInput, setMemberInput] = useState('');
  const [sendingMember, setSendingMember] = useState(false);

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

  const loadTranscript = useCallback(async (teamName: string, memberName: string) => {
    try {
      const res = await api.getTeamMemberTranscript(teamName, memberName);
      setMemberMessages(res.messages);
    } catch {
      setMemberMessages([]);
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

  useEffect(() => {
    if (!activeMember || !selectedTeam) return;
    void loadTranscript(selectedTeam, activeMember.name);
    const id = window.setInterval(() => {
      void loadTranscript(selectedTeam, activeMember.name);
    }, 2000);
    return () => window.clearInterval(id);
  }, [activeMember, selectedTeam, loadTranscript]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (activeMember) {
          setActiveMember(null);
        } else if (drawerOpen) {
          setDrawerOpen(false);
        }
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [activeMember, drawerOpen]);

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
      await api.sendTeamOrchestrator(selectedTeam, prompt);
      setOrchInput('');
      await loadDetail(selectedTeam);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to message orchestrator');
    } finally {
      setSendingOrch(false);
    }
  };

  const handleSendMember = async (e: React.FormEvent) => {
    e.preventDefault();
    const body = memberInput.trim();
    if (!body || !selectedTeam || !activeMember || sendingMember) return;
    setSendingMember(true);
    try {
      await api.sendTeamMemberMessage(selectedTeam, activeMember.name, body, true);
      setMemberInput('');
      setMemberMessages((prev) => [...prev, { role: 'user', content: body }]);
      await loadDetail(selectedTeam);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Failed to message member');
    } finally {
      setSendingMember(false);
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
      <header className="team-topbar">
        <div className="team-topbar-left">
          {!sidebarOpen && (
            <button
              type="button"
              className="team-icon-btn"
              onClick={onToggleSidebar}
              title="Open sidebar"
            >
              <PanelLeft size={16} />
            </button>
          )}
          <span className="team-title">TEAM</span>
          {teams.length > 0 && (
            <select
              className="team-select"
              value={selectedTeam}
              onChange={(e) => {
                setSelectedTeam(e.target.value);
                setActiveMember(null);
                setBoardDraft('');
              }}
            >
              {teams.map((t) => (
                <option key={t.name} value={t.name}>
                  {t.name} ({t.members.length})
                </option>
              ))}
            </select>
          )}
          {detail && (
            <div className="team-meta-row">
              <span className="team-meta-chip">{detail.states.length} MEMBERS</span>
              <span className="team-meta-chip">
                {detail.team.shared_memory ? 'SHARED MEMORY' : 'ISOLATED'}
              </span>
              <span className="team-meta-chip">THINKING: HIGH</span>
            </div>
          )}
        </div>

        <div className="team-topbar-right">
          <button
            type="button"
            className={`team-btn ${drawerOpen ? 'active' : ''}`}
            onClick={() => setDrawerOpen((v) => !v)}
          >
            <MessageSquare size={13} />
            <span>Log / Board</span>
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
        </div>
      </header>

      {error && <div className="team-error">{error}</div>}

      {teams.length === 0 ? (
        <div className="team-empty">
          <div className="team-empty-title">No teams registered yet</div>
          <div className="team-empty-sub">
            In chat, run <code>/team</code> to create a job-based team space, then launch via{' '}
            <code>luna team &lt;name&gt;</code> or return here.
          </div>
        </div>
      ) : activeMember ? (
        <div className="team-member-screen">
          <div className="team-member-header">
            <button
              type="button"
              className="team-btn"
              onClick={() => setActiveMember(null)}
            >
              <ArrowLeft size={13} />
              <span>Back to team</span>
            </button>
            <div className="team-member-heading">
              <span className="team-member-name">{activeMember.name}</span>
              <span className="team-member-role">
                {activeMember.is_orchestrator ? 'ORCHESTRATOR' : activeMember.role}
              </span>
              <span className="team-meta-chip">{activeMember.session_id}</span>
              <span className="team-meta-chip">
                thinking: {activeMember.reasoning_effort || 'high'}
              </span>
            </div>
          </div>

          <div className="team-member-transcript">
            {memberMessages.length === 0 ? (
              <div className="team-empty-sub">
                No conversation history yet for {activeMember.name}. Send a message below.
              </div>
            ) : (
              memberMessages.map((msg, idx) => (
                <div key={idx} className={`team-chat-msg team-chat-${msg.role}`}>
                  <div className="team-chat-role">{msg.role.toUpperCase()}</div>
                  <div className="team-chat-body">{msg.content}</div>
                </div>
              ))
            )}
          </div>

          <form className="team-member-composer" onSubmit={handleSendMember}>
            <input
              type="text"
              value={memberInput}
              onChange={(e) => setMemberInput(e.target.value)}
              placeholder={`Message ${activeMember.name}...`}
              disabled={sendingMember}
            />
            <button type="submit" className="team-send-btn" disabled={sendingMember}>
              <Send size={14} />
              <span>Send</span>
            </button>
          </form>
        </div>
      ) : (
        <div className="team-stage">
          <div className="team-grid">
            {(detail?.states ?? []).map((member) => (
              <button
                key={member.name}
                type="button"
                className={`team-card ${member.is_orchestrator ? 'orchestrator' : ''} status-${member.status}`}
                onClick={() => setActiveMember(member)}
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

          {/* Floating center input box communicating ONLY with the orchestrator */}
          <form className="team-float-composer" onSubmit={handleSendOrchestrator}>
            <div className="team-float-label">
              ORCHESTRATOR · {orchestrator?.name || 'orchestrator'}
            </div>
            <div className="team-float-row">
              <input
                type="text"
                value={orchInput}
                onChange={(e) => setOrchInput(e.target.value)}
                placeholder={`Talk to ${orchestrator?.name || 'orchestrator'} (coordinates teammates)...`}
                disabled={sendingOrch}
              />
              <button type="submit" className="team-send-btn" disabled={sendingOrch}>
                <Send size={14} />
              </button>
            </div>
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
