import React, { useEffect, useMemo, useRef, useState } from 'react';
import {
  Search,
  MessageSquare,
  Zap,
  Maximize2,
  Palette,
  GitCompare,
  Plug,
  Webhook,
  Smartphone,
  Keyboard,
  Brain,
  Sparkles,
  X,
} from 'lucide-react';
import type { GuiSessionItem } from '../types';

export interface PaletteCommand {
  id: string;
  label: string;
  description?: string;
  group: 'Actions' | 'Layout & Theme' | 'TUI Parity' | 'Sessions';
  shortcut?: string;
  icon: React.ReactNode;
  run: () => void;
}

interface CommandPaletteProps {
  isOpen: boolean;
  onClose: () => void;
  sessions: GuiSessionItem[];
  onSelectSession: (id: string) => void;
  actions: Array<{
    id: string;
    label: string;
    description?: string;
    group: 'Actions' | 'Layout & Theme' | 'TUI Parity';
    shortcut?: string;
    iconKey: string;
    run: () => void;
  }>;
}

function renderIcon(key: string): React.ReactNode {
  switch (key) {
    case 'width':
      return <Maximize2 size={14} />;
    case 'theme':
      return <Palette size={14} />;
    case 'diff':
      return <GitCompare size={14} />;
    case 'mcp':
      return <Plug size={14} />;
    case 'hooks':
      return <Webhook size={14} />;
    case 'pair':
      return <Smartphone size={14} />;
    case 'keys':
      return <Keyboard size={14} />;
    case 'kg':
      return <Brain size={14} />;
    case 'skills':
      return <Sparkles size={14} />;
    default:
      return <Zap size={14} />;
  }
}

export const CommandPalette: React.FC<CommandPaletteProps> = ({
  isOpen,
  onClose,
  sessions,
  onSelectSession,
  actions,
}) => {
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (isOpen) {
      setQuery('');
      setSelected(0);
      requestAnimationFrame(() => inputRef.current?.focus());
    }
  }, [isOpen]);

  const items = useMemo<PaletteCommand[]>(() => {
    const base: PaletteCommand[] = actions.map((a) => ({
      id: a.id,
      label: a.label,
      description: a.description,
      group: a.group,
      shortcut: a.shortcut,
      icon: renderIcon(a.iconKey),
      run: a.run,
    }));
    const sessionItems: PaletteCommand[] = sessions.slice(0, 60).map((s) => {
      const label = s.record.name || s.record.title || `Session ${s.record.id.slice(0, 8)}`;
      return {
        id: `session:${s.record.id}`,
        label,
        description: `Switch conversation · ${s.record.message_count ?? 0} msgs`,
        group: 'Sessions',
        icon: <MessageSquare size={14} />,
        run: () => onSelectSession(s.record.id),
      };
    });
    const all = [...base, ...sessionItems];
    const q = query.trim().toLowerCase();
    if (!q) return all;
    return all.filter(
      (item) =>
        item.label.toLowerCase().includes(q) ||
        (item.description || '').toLowerCase().includes(q) ||
        item.group.toLowerCase().includes(q)
    );
  }, [actions, sessions, query, onSelectSession]);

  useEffect(() => {
    setSelected(0);
  }, [query]);

  if (!isOpen) return null;

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      onClose();
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      setSelected((i) => (items.length ? (i + 1) % items.length : 0));
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setSelected((i) => (items.length ? (i - 1 + items.length) % items.length : 0));
    } else if (e.key === 'Enter' && items[selected]) {
      e.preventDefault();
      items[selected].run();
      onClose();
    }
  };

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Command Palette"
      onClick={onClose}
    >
      <div
        className="modal-panel palette-modal"
        onClick={(e) => e.stopPropagation()}
        onKeyDown={handleKeyDown}
      >
        <div className="palette-search-row">
          <Search size={16} style={{ color: 'var(--text-muted)' }} />
          <input
            ref={inputRef}
            type="text"
            className="palette-search-input"
            placeholder="Jump to session, run command, open tool, change layout…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
          <span className="header-kbd">Esc</span>
        </div>
        <div className="palette-list">
          {items.length === 0 ? (
            <div style={{ padding: '24px', textAlign: 'center', color: 'var(--text-muted)' }}>
              No matches for &ldquo;{query}&rdquo;
            </div>
          ) : (
            items.map((item, idx) => (
              <button
                key={item.id}
                type="button"
                className={`palette-row ${idx === selected ? 'active' : ''}`}
                onMouseEnter={() => setSelected(idx)}
                onClick={() => {
                  item.run();
                  onClose();
                }}
              >
                <span style={{ display: 'flex', alignItems: 'center', gap: 10, minWidth: 0 }}>
                  <span style={{ color: 'var(--text-muted)', display: 'flex' }}>{item.icon}</span>
                  <span
                    style={{
                      display: 'flex',
                      flexDirection: 'column',
                      minWidth: 0,
                      gap: 1,
                    }}
                  >
                    <span
                      style={{
                        fontSize: 13.5,
                        whiteSpace: 'nowrap',
                        overflow: 'hidden',
                        textOverflow: 'ellipsis',
                      }}
                    >
                      {item.label}
                    </span>
                    {item.description && (
                      <span
                        style={{
                          fontSize: 11.5,
                          color: 'var(--text-muted)',
                          whiteSpace: 'nowrap',
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                        }}
                      >
                        {item.description}
                      </span>
                    )}
                  </span>
                </span>
                <span style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                  <span style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>{item.group}</span>
                  {item.shortcut && <span className="header-kbd">{item.shortcut}</span>}
                </span>
              </button>
            ))
          )}
        </div>
      </div>
    </div>
  );
};

interface ShortcutsModalProps {
  isOpen: boolean;
  onClose: () => void;
}

const SHORTCUT_ROWS: Array<{ keys: string; desc: string }> = [
  { keys: 'Ctrl+K / Ctrl+P', desc: 'Open Command Palette (actions, tools, sessions)' },
  { keys: 'Ctrl+B', desc: 'Toggle sidebar open / collapsed' },
  { keys: 'Ctrl+Shift+W', desc: 'Cycle reading width (Focused → Balanced → Wide → Full)' },
  { keys: 'Ctrl+Shift+Z', desc: 'Toggle Zen Mode (hide sidebar & maximize chat)' },
  { keys: 'Ctrl+F', desc: 'Open in-conversation Find bar' },
  { keys: 'Ctrl+/', desc: 'Toggle Keyboard Shortcuts sheet' },
  { keys: 'Shift+Tab', desc: 'Cycle agent mode (Work → Plan → Auto)' },
  { keys: 'Ctrl+Enter', desc: 'Queue message while a turn is running' },
  { keys: 'Ctrl+Shift+E', desc: 'Toggle expanded composer editor' },
  { keys: 'Esc', desc: 'Close modal / Find bar / stop streaming menu' },
];

export const ShortcutsModal: React.FC<ShortcutsModalProps> = ({ isOpen, onClose }) => {
  if (!isOpen) return null;
  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Keyboard Shortcuts"
      onClick={onClose}
    >
      <div
        className="modal-panel"
        style={{ width: 'min(520px, 94vw)' }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-header">
          <span className="modal-title">Keyboard Shortcuts</span>
          <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
            <X size={16} />
          </button>
        </div>
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: 10 }}>
          {SHORTCUT_ROWS.map((row) => (
            <div
              key={row.keys}
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                padding: '7px 10px',
                borderRadius: 8,
                background: 'rgba(255,255,255,0.03)',
                gap: 12,
              }}
            >
              <span style={{ fontSize: 13, color: 'var(--text-secondary)' }}>{row.desc}</span>
              <span className="header-kbd" style={{ fontSize: 11, whiteSpace: 'nowrap' }}>
                {row.keys}
              </span>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
};
