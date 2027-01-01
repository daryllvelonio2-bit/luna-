import React, { useState, useMemo, useRef, useEffect } from 'react';
import type { GuiSessionItem, PluginAgentEntry } from '../types';
import {
  MessageSquare,
  Clock,
  Layers,
  BookOpen,
  Users,
  Settings,
  Plus,
  SquarePen,
  Trash2,
  GitFork,
  Edit2,
  Bot,
  Check,
  X,
  FolderOpen,
  Search,
  Calendar,
  Pin,
  ChevronRight,
  ChevronDown,
} from 'lucide-react';
import { SidebarToggleIcon } from './SidebarToggleIcon';

interface SidebarProps {
  isOpen: boolean;
  onOpen: () => void;
  onClose: () => void;
  currentTab: 'chat' | 'automations' | 'plugins' | 'memories' | 'teams';
  onSelectTab: (tab: 'chat' | 'automations' | 'plugins' | 'memories' | 'teams') => void;
  sessions: GuiSessionItem[];
  activeSessionId: string | null;
  onSelectSession: (id: string) => void;
  onNewSession: (agentId?: string | null) => void;
  onForkSession: (id: string) => void;
  onDeleteSession: (id: string) => void;
  onRenameSession: (id: string, name: string) => void;
  sidebarAgents: PluginAgentEntry[];
  workspaceRoot: string;
  onOpenWorkspacePicker: () => void;
  onOpenSettings: () => void;
  theme: 'dark' | 'light';
  onToggleTheme: () => void;
}

// Collapse repeated automation/worker runs (e.g. 20x "⚡ shiina-session-wa...")
// into clean expandable stacks so real chats never get buried.
type SidebarEntry =
  | { kind: 'single'; item: GuiSessionItem }
  | { kind: 'stack'; key: string; label: string; items: GuiSessionItem[] };

function buildSidebarEntries(
  list: GuiSessionItem[],
  pinnedIds: Record<string, boolean>
): SidebarEntry[] {
  const pinned: GuiSessionItem[] = [];
  const rest: GuiSessionItem[] = [];
  for (const s of list) {
    if (pinnedIds[s.record.id]) pinned.push(s);
    else rest.push(s);
  }

  const entries: SidebarEntry[] = [];
  for (const p of pinned) entries.push({ kind: 'single', item: p });

  const byPrefix = new Map<string, GuiSessionItem[]>();
  const orderedKeys: Array<{ key: string; isStackCandidate: boolean; item?: GuiSessionItem }> = [];
  for (const s of rest) {
    const raw = (s.record.name || s.record.title || s.record.id).trim();
    const isAuto = raw.startsWith('⚡') || raw.includes('-session-watch');
    if (isAuto) {
      const base = raw.split(/\s*[\u2014–·#]\s*/)[0].slice(0, 26).trim();
      const stack = byPrefix.get(base) || [];
      if (stack.length === 0) {
        orderedKeys.push({ key: base, isStackCandidate: true });
      }
      stack.push(s);
      byPrefix.set(base, stack);
    } else {
      orderedKeys.push({ key: s.record.id, isStackCandidate: false, item: s });
    }
  }

  for (const ok of orderedKeys) {
    if (!ok.isStackCandidate && ok.item) {
      entries.push({ kind: 'single', item: ok.item });
    } else {
      const stack = byPrefix.get(ok.key) || [];
      if (stack.length >= 2) {
        entries.push({ kind: 'stack', key: ok.key, label: ok.key, items: stack });
      } else if (stack[0]) {
        entries.push({ kind: 'single', item: stack[0] });
      }
    }
  }
  return entries;
}

export const Sidebar: React.FC<SidebarProps> = React.memo(
  ({
    isOpen,
    onOpen,
    onClose,
    currentTab,
    onSelectTab,
    sessions,
    activeSessionId,
    onSelectSession,
    onNewSession,
    onForkSession,
    onDeleteSession,
    onRenameSession,
    sidebarAgents,
    workspaceRoot,
    onOpenWorkspacePicker,
    onOpenSettings,
    theme,
    onToggleTheme,
  }) => {
    const [editingId, setEditingId] = useState<string | null>(null);
    const [editingName, setEditingName] = useState('');
    const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
    const [filter, setFilter] = useState('');
    const [searchOpen, setSearchOpen] = useState(false);
    const [agentsOpen, setAgentsOpen] = useState<boolean>(() => {
      try {
        return localStorage.getItem('luna.sidebarAgentsOpen.v1') === '1';
      } catch {
        return false;
      }
    });
    useEffect(() => {
      if (currentTab === 'automations' || currentTab === 'plugins' || currentTab === 'teams') {
        setAgentsOpen(true);
      }
    }, [currentTab]);
    const toggleAgentsFolder = () => {
      setAgentsOpen((prev) => {
        const next = !prev;
        try {
          localStorage.setItem('luna.sidebarAgentsOpen.v1', next ? '1' : '0');
        } catch {
          // ignore quota
        }
        return next;
      });
    };
    const [expandedStacks, setExpandedStacks] = useState<Record<string, boolean>>({});
    const [pinnedIds, setPinnedIds] = useState<Record<string, boolean>>(() => {
      try {
        const raw = localStorage.getItem('luna.pinnedSessions.v1');
        return raw ? (JSON.parse(raw) as Record<string, boolean>) : {};
      } catch {
        return {};
      }
    });
    const togglePin = (sid: string) => {
      setPinnedIds((prev) => {
        const next = { ...prev, [sid]: !prev[sid] };
        if (!next[sid]) delete next[sid];
        try {
          localStorage.setItem('luna.pinnedSessions.v1', JSON.stringify(next));
        } catch {
          // ignore quota
        }
        return next;
      });
    };
    const [visibleLimit, setVisibleLimit] = useState(40);
    const filterInputRef = useRef<HTMLInputElement>(null);
    const pendingSearchFocusRef = useRef(false);
    void theme;
    void onToggleTheme;

    useEffect(() => {
      if (isOpen && pendingSearchFocusRef.current) {
        pendingSearchFocusRef.current = false;
        requestAnimationFrame(() => filterInputRef.current?.focus());
      }
    }, [isOpen]);

    const filteredSessions = useMemo(() => {
      const q = filter.trim().toLowerCase();
      return sessions.filter((s) => {
        const sid = s.record.id;
        const label = (s.record.name || s.record.title || sid).toLowerCase();
        if (q && !label.includes(q)) return false;
        return true;
      });
    }, [sessions, filter]);

    const activeEntries = useMemo(
      () => buildSidebarEntries(filteredSessions.filter((s) => Boolean(s.is_active)), pinnedIds),
      [filteredSessions, pinnedIds]
    );
    const idleEntries = useMemo(
      () => buildSidebarEntries(filteredSessions.filter((s) => !s.is_active), pinnedIds),
      [filteredSessions, pinnedIds]
    );
    const totalEntries = activeEntries.length + idleEntries.length;
    const visibleActiveEntries = useMemo(
      () => activeEntries.slice(0, visibleLimit),
      [activeEntries, visibleLimit]
    );
    const visibleIdleEntries = useMemo(() => {
      const remaining = Math.max(0, visibleLimit - visibleActiveEntries.length);
      return idleEntries.slice(0, remaining);
    }, [idleEntries, visibleActiveEntries.length, visibleLimit]);

    if (!isOpen) {
      return (
        <aside className="sidebar-rail" aria-label="Minimized navigation">
          <div className="sidebar-rail-top">
            <button
              type="button"
              className="sidebar-rail-logo-btn"
              onClick={onOpen}
              title="Expand sidebar"
              aria-label="Expand sidebar"
            >
              <svg width="20" height="20" viewBox="0 0 24 24" fill="none" aria-hidden="true">
                <path
                  d="M20.5 14.5A8.5 8.5 0 0 1 9.5 3.5a8.5 8.5 0 1 0 11 11Z"
                  fill="currentColor"
                />
              </svg>
            </button>
          </div>

          <div className="sidebar-rail-nav">
            <button
              type="button"
              className="sidebar-rail-btn"
              onClick={() => {
                onNewSession(null);
                onSelectTab('chat');
              }}
              title="New Chat"
              aria-label="New Chat"
            >
              <SquarePen size={17} />
            </button>

            <button
              type="button"
              className="sidebar-rail-btn"
              onClick={() => {
                pendingSearchFocusRef.current = true;
                onOpen();
              }}
              title="Search conversations"
              aria-label="Search conversations"
            >
              <Search size={17} />
            </button>

            <button
              type="button"
              className={`sidebar-rail-btn ${currentTab === 'automations' ? 'active' : ''}`}
              onClick={() => onSelectTab('automations')}
              title="Automations"
              aria-label="Automations"
            >
              <Clock size={17} />
            </button>

            <button
              type="button"
              className={`sidebar-rail-btn ${currentTab === 'plugins' ? 'active' : ''}`}
              onClick={() => onSelectTab('plugins')}
              title="Plugins"
              aria-label="Plugins"
            >
              <Layers size={17} />
            </button>

            <button
              type="button"
              className={`sidebar-rail-btn ${currentTab === 'memories' ? 'active' : ''}`}
              onClick={() => onSelectTab('memories')}
              title="Memory & Notes"
              aria-label="Memory & Notes"
            >
              <BookOpen size={17} />
            </button>

            <button
              type="button"
              className={`sidebar-rail-btn ${currentTab === 'teams' ? 'active' : ''}`}
              onClick={() => onSelectTab('teams')}
              title="Teams"
              aria-label="Teams"
            >
              <Users size={17} />
            </button>
          </div>

          <div className="sidebar-rail-footer">
            <button
              type="button"
              className="sidebar-rail-btn"
              onClick={onOpenSettings}
              title="Settings"
              aria-label="Settings"
            >
              <Settings size={17} />
            </button>
          </div>
        </aside>
      );
    }

    const commitRename = (sid: string) => {
      const trimmed = editingName.trim();
      if (trimmed) {
        onRenameSession(sid, trimmed);
      }
      setEditingId(null);
    };

    const workspaceFolderName =
      workspaceRoot.split('/').filter(Boolean).pop() || workspaceRoot || 'Workspace';

    const renderSessionRow = (item: GuiSessionItem, nested = false) => {
      const sid = item.record.id;
      const isActive = sid === activeSessionId && currentTab === 'chat';
      const isPinned = Boolean(pinnedIds[sid]);
      const displayName =
        item.record.name || item.record.title || `Session ${sid.slice(0, 7)}`;

      if (editingId === sid) {
        return (
          <div key={sid} className="session-item session-item-editing">
            <input
              type="text"
              className="session-rename-input"
              value={editingName}
              autoFocus
              onChange={(e) => setEditingName(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') commitRename(sid);
                if (e.key === 'Escape') setEditingId(null);
              }}
              onBlur={() => commitRename(sid)}
            />
          </div>
        );
      }

      return (
        <div
          key={sid}
          className={`session-item ${isActive ? 'active' : ''}`}
          style={nested ? { paddingLeft: 18 } : undefined}
          onClick={() => {
            onSelectSession(sid);
            onSelectTab('chat');
            setConfirmDeleteId(null);
          }}
        >
          {item.is_active && <span className="session-active-dot" title="Active" aria-label="Active" />}
          <span className="session-name" title={displayName}>
            {isPinned ? '★ ' : ''}
            {displayName}
          </span>
          <div
            className={`session-actions ${confirmDeleteId === sid ? 'visible' : ''}`}
            onClick={(e) => e.stopPropagation()}
          >
            {confirmDeleteId === sid ? (
              <>
                <button
                  type="button"
                  className="action-btn action-btn-danger"
                  title="Confirm delete"
                  aria-label="Confirm delete"
                  onClick={() => {
                    setConfirmDeleteId(null);
                    onDeleteSession(sid);
                  }}
                >
                  <Check size={13} />
                </button>
                <button
                  type="button"
                  className="action-btn"
                  title="Cancel"
                  aria-label="Cancel delete"
                  onClick={() => setConfirmDeleteId(null)}
                >
                  <X size={13} />
                </button>
              </>
            ) : (
              <>
                <button
                  type="button"
                  className="action-btn"
                  title={isPinned ? 'Unpin' : 'Pin'}
                  aria-label={isPinned ? 'Unpin conversation' : 'Pin conversation'}
                  onClick={() => togglePin(sid)}
                >
                  <Pin size={12} style={isPinned ? { color: 'var(--warning)' } : undefined} />
                </button>
                <button
                  type="button"
                  className="action-btn"
                  title="Rename"
                  aria-label="Rename conversation"
                  onClick={() => {
                    setEditingId(sid);
                    setEditingName(displayName);
                  }}
                >
                  <Edit2 size={12} />
                </button>
                <button
                  type="button"
                  className="action-btn"
                  title="Fork"
                  aria-label="Fork conversation"
                  onClick={() => onForkSession(sid)}
                >
                  <GitFork size={12} />
                </button>
                <button
                  type="button"
                  className="action-btn"
                  title="Delete"
                  aria-label="Delete conversation"
                  onClick={() => setConfirmDeleteId(sid)}
                >
                  <Trash2 size={12} />
                </button>
              </>
            )}
          </div>
        </div>
      );
    };

    const renderEntry = (entry: SidebarEntry) => {
      if (entry.kind === 'single') {
        return renderSessionRow(entry.item);
      }
      const isOpenStack = Boolean(expandedStacks[entry.key]);
      return (
        <div key={`stack-${entry.key}`} style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
          <button
            type="button"
            className="session-stack-row"
            onClick={() =>
              setExpandedStacks((prev) => ({ ...prev, [entry.key]: !prev[entry.key] }))
            }
            title={`${entry.label} (${entry.items.length} grouped runs)`}
          >
            <span
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 5,
                minWidth: 0,
                flex: '1 1 auto',
              }}
            >
              {isOpenStack ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
              <span
                style={{
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                  minWidth: 0,
                }}
              >
                {entry.label}
              </span>
            </span>
            <span className="session-stack-count">{entry.items.length}</span>
          </button>
          {isOpenStack && entry.items.map((sub) => renderSessionRow(sub, true))}
        </div>
      );
    };

    return (
      <aside
        className="sidebar"
        onScroll={(e) => {
          if (e.currentTarget.scrollLeft !== 0) e.currentTarget.scrollLeft = 0;
        }}
      >
        <div className="sidebar-header">
          <div className="brand-title">
            <span className="brand-mark" aria-hidden="true">
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none">
                <path
                  d="M20.5 14.5A8.5 8.5 0 0 1 9.5 3.5a8.5 8.5 0 1 0 11 11Z"
                  fill="currentColor"
                />
              </svg>
            </span>
            <span>Luna</span>
          </div>

          <div className="sidebar-header-actions">
            <button
              type="button"
              className="icon-btn"
              onClick={() => {
                setSearchOpen((open) => {
                  const next = !open;
                  if (next) {
                    window.requestAnimationFrame(() => filterInputRef.current?.focus());
                  } else {
                    setFilter('');
                  }
                  return next;
                });
              }}
              title="Search conversations"
              aria-label="Search conversations"
            >
              <Search size={15} />
            </button>
            <button
              type="button"
              className="icon-btn"
              onClick={onClose}
              title="Collapse sidebar"
              aria-label="Collapse sidebar"
            >
              <SidebarToggleIcon side="left" size={16} />
            </button>
          </div>
        </div>

        <div className="sidebar-top-action">
          <button
            type="button"
            className="new-chat-btn"
            onClick={() => {
              onNewSession(null);
              onSelectTab('chat');
            }}
          >
            <Plus size={15} />
            <span>New Chat</span>
          </button>
        </div>

        <nav className="sidebar-nav" aria-label="Main navigation">
          <button
            type="button"
            className="nav-item"
            onClick={onOpenWorkspacePicker}
            title={`Workspace: ${workspaceRoot}`}
          >
            <FolderOpen size={15} />
            <span className="sidebar-nav-truncate">{workspaceFolderName}</span>
          </button>
          <button
            type="button"
            className={`nav-item ${currentTab === 'memories' ? 'active' : ''}`}
            onClick={() => onSelectTab('memories')}
          >
            <BookOpen size={15} />
            <span>Memory & Notes</span>
          </button>

          <div className="sidebar-folder">
            <button
              type="button"
              className={`nav-item sidebar-folder-toggle ${
                !agentsOpen && (currentTab === 'teams' || currentTab === 'plugins' || currentTab === 'automations')
                  ? 'active'
                  : ''
              }`}
              onClick={toggleAgentsFolder}
              aria-expanded={agentsOpen}
            >
              <Bot size={15} />
              <span className="sidebar-folder-label">Agents</span>
              {agentsOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
            </button>
            {agentsOpen && (
              <div className="sidebar-folder-body">
                <button
                  type="button"
                  className={`nav-item sidebar-folder-item ${currentTab === 'teams' ? 'active' : ''}`}
                  onClick={() => onSelectTab('teams')}
                >
                  <Users size={14} />
                  <span>Teams</span>
                </button>
                <button
                  type="button"
                  className={`nav-item sidebar-folder-item ${currentTab === 'plugins' ? 'active' : ''}`}
                  onClick={() => onSelectTab('plugins')}
                >
                  <Layers size={14} />
                  <span>Plugins</span>
                </button>
                <button
                  type="button"
                  className={`nav-item sidebar-folder-item ${currentTab === 'automations' ? 'active' : ''}`}
                  onClick={() => onSelectTab('automations')}
                >
                  <Clock size={14} />
                  <span>Automations</span>
                </button>
                {sidebarAgents.map((agent) => (
                  <button
                    key={agent.id}
                    type="button"
                    className="nav-item sidebar-folder-item sidebar-agent-item"
                    title={agent.description}
                    onClick={() => {
                      onNewSession(agent.id);
                      onSelectTab('chat');
                    }}
                  >
                    <span className="session-item-agent">
                      {agent.id.includes('scheduler') ? <Calendar size={14} /> : <Bot size={14} />}
                      <span className="session-name">{agent.name}</span>
                    </span>
                    <Plus size={12} className="session-agent-plus" />
                  </button>
                ))}
              </div>
            )}
          </div>
        </nav>

        <div className="sidebar-conversations">
          <div className="sidebar-group-label">Conversations</div>
          {searchOpen && (
            <div className="sidebar-search-wrap" style={{ marginBottom: 6 }}>
              <Search size={12} className="sidebar-search-icon" />
              <input
                ref={filterInputRef}
                type="text"
                className="sidebar-search-input"
                placeholder="Search..."
                value={filter}
                onChange={(e) => setFilter(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Escape') {
                    setFilter('');
                    setSearchOpen(false);
                  }
                }}
                onBlur={() => {
                  if (!filter.trim()) setSearchOpen(false);
                }}
              />
            </div>
          )}
          <div className="session-list">
            {visibleActiveEntries.length > 0 && (
              <>
                <div className="session-section-label">Active</div>
                {visibleActiveEntries.map(renderEntry)}
              </>
            )}
            {visibleIdleEntries.length > 0 && (
              <>
                {visibleActiveEntries.length > 0 && (
                  <div className="session-section-label">Idle</div>
                )}
                {visibleIdleEntries.map(renderEntry)}
              </>
            )}

            {totalEntries > visibleLimit && (
              <button
                type="button"
                className="sidebar-show-more"
                onClick={() => setVisibleLimit((v) => v + 50)}
              >
                Show more ({totalEntries - visibleLimit})
              </button>
            )}
          </div>
        </div>

        <div className="sidebar-footer">
          <button type="button" className="nav-item w-full" onClick={onOpenSettings}>
            <Settings size={15} />
            <span>Settings</span>
          </button>
        </div>
      </aside>
    );
  }
);
