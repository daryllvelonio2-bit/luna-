import React, { useState, useRef, useEffect, useMemo } from 'react';
import type {
  AgentMode,
  SkillSummary,
  WorkerProfile,
} from '../types';
import {
  ArrowUp,
  Square,
  ChevronDown,
  Plus,
  SquarePen,
  Mic,
  MicOff,
  X,
  Brain,
  CornerDownRight,
  ListPlus,
  Maximize2,
  Minimize2,
} from 'lucide-react';
import { TokenHarborUsage } from './TokenHarborUsage';
import type { BrowserPendingAttachment } from './browser/types';

export interface SlashItem {
  cmd: string;
  desc: string;
  category: 'command' | 'worker' | 'skill';
  hasArg?: boolean;
  prefill?: string;
}

const BUILTIN_SLASH_COMMANDS: SlashItem[] = [
  { cmd: '/model', desc: 'Pick provider, account, and model', category: 'command' },
  { cmd: '/update', desc: 'Check for and install updates to Luna', category: 'command' },
  { cmd: '/skills pin', desc: 'Pin skills to this session or globally', category: 'command' },
  { cmd: '/skills', desc: 'List installed skills & MCP servers', category: 'command' },
  { cmd: '/pin', desc: 'Pin skills to this session or globally', category: 'command' },
  { cmd: '/thinking', desc: 'Set thinking / reasoning effort', category: 'command', hasArg: true },
  { cmd: '/plan', desc: 'Toggle read-only plan mode', category: 'command' },
  { cmd: '/mode', desc: 'Switch build / auto / plan mode', category: 'command', hasArg: true },
  {
    cmd: '/automation',
    desc: 'Guide a new scheduled workflow in conversation',
    category: 'command',
    hasArg: true,
    prefill: '/automation guide me with creating an  automation ',
  },
  {
    cmd: '/plugin',
    desc: 'Guide creating and compiling a TypeScript plugin',
    category: 'command',
    hasArg: true,
    prefill: '/plugin help me create a ',
  },
  { cmd: '/compact', desc: 'Compact conversation history now', category: 'command' },
  { cmd: '/continue', desc: 'Resume the agent from its last turn', category: 'command' },
  { cmd: '/summarize', desc: 'Summarize and start a fresh chat', category: 'command' },
  { cmd: '/usage', desc: 'View session and global token/cost usage', category: 'command' },
  { cmd: '/todo', desc: 'Todos appear as cards in the conversation', category: 'command' },
  { cmd: '/diff', desc: 'Review file changes per turn', category: 'command' },
  { cmd: '/rewind', desc: 'Restore workspace to a checkpoint', category: 'command' },
  { cmd: '/goal', desc: 'Start or stop autonomous goal loop', category: 'command', hasArg: true },
  { cmd: '/subagents', desc: 'Inspect delegated subagents & background jobs', category: 'command' },
  { cmd: '/remember', desc: 'Run memory distillation pass now', category: 'command' },
  { cmd: '/memory', desc: 'Set project memory scope or reset', category: 'command', hasArg: true },
  { cmd: '/connect', desc: 'Manage provider accounts & API keys', category: 'command' },
  { cmd: '/worker', desc: 'Configure background workers', category: 'command' },
  { cmd: '/heartbeat', desc: 'View live system & tool health', category: 'command' },
  { cmd: '/settings', desc: 'Open settings', category: 'command' },
  { cmd: '/fork', desc: 'Fork this conversation', category: 'command' },
  { cmd: '/new', desc: 'Start a new conversation', category: 'command' },
  { cmd: '/name', desc: 'Rename this conversation', category: 'command', hasArg: true },
  { cmd: '/delete', desc: 'Delete this conversation', category: 'command' },
  { cmd: '/shortcuts', desc: 'Show keyboard shortcuts', category: 'command' },
  { cmd: '/help', desc: 'Show keyboard shortcuts & command palette', category: 'command' },
  { cmd: '/wide', desc: 'Cycle screen width (focused / balanced / wide / full)', category: 'command' },
  { cmd: '/zen', desc: 'Toggle Zen Mode (hide sidebar & maximize chat)', category: 'command' },
];

const EFFORTS: Array<{ value: string; label: string }> = [
  { value: 'off', label: 'Off' },
  { value: 'minimal', label: 'Minimal' },
  { value: 'low', label: 'Low' },
  { value: 'medium', label: 'Medium' },
  { value: 'high', label: 'High' },
  { value: 'xhigh', label: 'XHigh' },
  { value: 'max', label: 'Max' },
];

interface ComposerProps {
  sessionId: string | null;
  workspaceRoot: string;
  showWorkspacePicker: boolean;
  landingMode?: boolean;
  provider: string;
  model: string;
  accountLabel?: string | null;
  mode: AgentMode;
  approvalsEnabled?: boolean;
  reasoningEffort: string | null;
  contextTokens: number;
  contextWindow: number;
  queuedCount: number;
  turnRunning: boolean;
  workers: Record<string, WorkerProfile>;
  skills: SkillSummary[];
  pluginCommands?: Array<{ pluginId: string; name: string; description: string }>;
  composerPrefill?: string | null;
  onClearComposerPrefill?: () => void;
  pendingCapture?: BrowserPendingAttachment | null;
  onConsumePendingCapture?: () => void;
  onSend: (text: string, images?: string[], sendMode?: 'steer' | 'queue' | 'continue') => void;
  onSlashCommand: (raw: string, images?: string[]) => boolean;
  onInterrupt: () => void;
  onChangeMode: (mode: AgentMode) => void;
  onSetApprovals?: (enabled: boolean) => void;
  onChangeReasoning: (effort: string | null) => void;
  onOpenModelPicker: (anchorRect?: DOMRect) => void;
  onOpenWorkspacePicker: () => void;
  onOpenUsage: () => void;
  onNotify?: (msg: string, kind?: 'info' | 'err') => void;
}

function shortModelLabel(model: string, provider: string): string {
  const raw = (model || provider || 'Model').trim();
  const leaf = raw.includes('/') ? raw.split('/').pop() || raw : raw;
  const cleaned = leaf.replace(/\s*\([^)]*\)\s*$/g, '').trim();
  const match = cleaned.match(/^(?:Gemini|Claude|GPT|DeepSeek|Llama|Qwen)\s+[\d.]+\s+(.+)$/i);
  if (match && match[1]) {
    return match[1].trim();
  }
  const parts = cleaned.split(/\s+/);
  if (parts.length >= 3 && /^[\d.]+$/.test(parts[1])) {
    return parts.slice(2).join(' ');
  }
  return cleaned || raw;
}

function formatCompactTokens(n: number): string {
  if (n >= 1000) return `${(n / 1000).toFixed(n >= 10000 ? 0 : 1)}k`;
  return String(n);
}

export const Composer: React.FC<ComposerProps> = React.memo(
  ({
    sessionId,
    workspaceRoot,
    showWorkspacePicker,
    landingMode = false,
    provider,
    model,
    accountLabel,
    mode,
    approvalsEnabled,
    reasoningEffort,
    contextTokens,
    contextWindow,
    queuedCount,
    turnRunning,
    workers,
    skills,
    pluginCommands,
    composerPrefill,
    onClearComposerPrefill,
    pendingCapture,
    onConsumePendingCapture,
    onSend,
    onSlashCommand,
    onInterrupt,
    onChangeMode,
    onSetApprovals,
    onChangeReasoning,
    onOpenModelPicker,
    onOpenWorkspacePicker,
    onOpenUsage,
    onNotify,
  }) => {
    const [input, setInput] = useState('');
    const [images, setImages] = useState<string[]>([]);
    const [slashIndex, setSlashIndex] = useState(0);
    const [slashDismissed, setSlashDismissed] = useState(false);
    const [expandedEditor, setExpandedEditor] = useState(false);
    const [thinkingOpen, setThinkingOpen] = useState(false);
    const [dictating, setDictating] = useState(false);
    const thinkingRef = useRef<HTMLDivElement>(null);
    const textareaRef = useRef<HTMLTextAreaElement>(null);
    const fileInputRef = useRef<HTMLInputElement>(null);
    const recognitionRef = useRef<{ stop: () => void } | null>(null);
    const slashListRef = useRef<HTMLDivElement>(null);
    const slashRowRefs = useRef<Array<HTMLButtonElement | null>>([]);
    void workspaceRoot;
    void showWorkspacePicker;
    void accountLabel;
    void onOpenWorkspacePicker;

    // Per-session drafts: switching conversations must not leak text or attached
    // images typed for one session into another. The previous session's draft is
    // parked and restored only when that session is selected again.
    const draftsRef = useRef<Map<string, { input: string; images: string[] }>>(new Map());
    const inputRef = useRef(input);
    inputRef.current = input;
    const imagesRef = useRef(images);
    imagesRef.current = images;
    const prevSessionIdRef = useRef(sessionId);

    useEffect(() => {
      const prevSessionId = prevSessionIdRef.current;
      if (prevSessionId === sessionId) return;
      if (prevSessionId) {
        draftsRef.current.set(prevSessionId, {
          input: inputRef.current,
          images: imagesRef.current,
        });
      }
      const draft = sessionId ? draftsRef.current.get(sessionId) : undefined;
      setInput(draft?.input ?? '');
      setImages(draft?.images ?? []);
      setSlashDismissed(false);
      setSlashIndex(0);
      setThinkingOpen(false);
      recognitionRef.current?.stop();
      recognitionRef.current = null;
      setDictating(false);
      prevSessionIdRef.current = sessionId;
    }, [sessionId]);

    useEffect(() => {
      if (composerPrefill != null) {
        const isQuote = composerPrefill.startsWith('> ');
        setInput((prev) => {
          if (!isQuote) return composerPrefill;
          const trimmed = prev.trimEnd();
          return trimmed ? `${trimmed}\n\n${composerPrefill}` : composerPrefill;
        });
        setSlashDismissed(true);
        onClearComposerPrefill?.();
        requestAnimationFrame(() => {
          if (textareaRef.current) {
            textareaRef.current.focus();
            const len = textareaRef.current.value.length;
            textareaRef.current.setSelectionRange(len, len);
          }
        });
      }
    }, [composerPrefill, onClearComposerPrefill]);

    useEffect(() => {
      if (!pendingCapture) return;
      if (pendingCapture.image) {
        setImages((prev) => [...prev, pendingCapture.image].slice(0, 6));
      }
      if (pendingCapture.contextMarkdown) {
        setInput((prev) => {
          const trimmed = prev.trimEnd();
          return trimmed
            ? `${trimmed}\n\n${pendingCapture.contextMarkdown}\n\n`
            : `${pendingCapture.contextMarkdown}\n\n`;
        });
        setSlashDismissed(true);
      }
      onConsumePendingCapture?.();
      requestAnimationFrame(() => {
        if (textareaRef.current) {
          textareaRef.current.focus();
          const len = textareaRef.current.value.length;
          textareaRef.current.setSelectionRange(len, len);
        }
      });
    }, [pendingCapture, onConsumePendingCapture]);

    useEffect(() => {
      if (!thinkingOpen) return;
      const closeOnPointer = (event: PointerEvent) => {
        if (!thinkingRef.current?.contains(event.target as Node)) setThinkingOpen(false);
      };
      const closeOnKey = (event: KeyboardEvent) => {
        if (event.key === 'Escape') setThinkingOpen(false);
      };
      document.addEventListener('pointerdown', closeOnPointer);
      document.addEventListener('keydown', closeOnKey);
      return () => {
        document.removeEventListener('pointerdown', closeOnPointer);
        document.removeEventListener('keydown', closeOnKey);
      };
    }, [thinkingOpen]);

    useEffect(() => {
      const el = textareaRef.current;
      if (!el) return;
      const applyCap = () => {
        // Cap by visible viewport too: on phones the keyboard shrinks
        // visualViewport, so 200px of textarea can cover most of the screen.
        const vvH = window.visualViewport?.height;
        const cap = vvH ? Math.min(200, Math.max(72, Math.round(vvH * 0.4))) : 200;
        el.style.height = 'auto';
        el.style.height = `${Math.min(el.scrollHeight, cap)}px`;
      };
      applyCap();
      const vv = window.visualViewport;
      vv?.addEventListener('resize', applyCap);
      return () => vv?.removeEventListener('resize', applyCap);
    }, [input]);

    const allSlashItems = useMemo(() => {
      const items: SlashItem[] = [...BUILTIN_SLASH_COMMANDS];
      Object.entries(workers || {}).forEach(([name, w]) => {
        items.push({
          cmd: `/${name}`,
          desc: `Worker · ${w.provider}/${w.model}`,
          category: 'worker',
          hasArg: true,
        });
      });
      (skills || []).forEach((s) => {
        items.push({
          cmd: `/${s.name}`,
          desc: s.description || `Skill (${s.source})`,
          category: 'skill',
          hasArg: true,
        });
      });
      (pluginCommands || []).forEach((pc) => {
        if (!items.some((it) => it.cmd === `/${pc.name}`)) {
          items.push({
            cmd: `/${pc.name}`,
            desc: pc.description || `Plugin command (${pc.pluginId})`,
            category: 'command',
            hasArg: true,
          });
        }
      });
      return items;
    }, [workers, skills, pluginCommands]);

    const slashQuery = useMemo(() => {
      if (slashDismissed || !input.startsWith('/') || input.includes('\n')) return null;
      const firstWord = input.split(/\s+/)[0];
      if (input.includes(' ')) return null;
      return firstWord.toLowerCase();
    }, [input, slashDismissed]);

    // All matches, best-first: exact/prefix wins over substring, commands
    // before workers before skills. The popover scrolls (see below), so
    // nothing is sliced away — an earlier `.slice(0, 10)` made the tail of
    // the list unreachable even though ArrowDown kept cycling through it.
    const slashMatches = useMemo(() => {
      if (slashQuery === null) return [];
      const q = slashQuery.replace(/^\//, '');
      const rank = (item: SlashItem): [number, number] => {
        const cmd = item.cmd.toLowerCase().replace(/^\//, '');
        const exact = cmd === q ? 0 : cmd.startsWith(q) ? 1 : cmd.includes(q) ? 2 : Number.MAX_SAFE_INTEGER;
        const cat = item.category === 'command' ? 0 : item.category === 'worker' ? 1 : 2;
        return [exact, cat];
      };
      return allSlashItems
        .filter((item) => {
          const [exact] = rank(item);
          return exact !== Number.MAX_SAFE_INTEGER;
        })
        .sort((a, b) => {
          const [ea, ca] = rank(a);
          const [eb, cb] = rank(b);
          return ea - eb || ca - cb || a.cmd.localeCompare(b.cmd);
        });
    }, [allSlashItems, slashQuery]);

    useEffect(() => {
      setSlashIndex(0);
    }, [slashQuery]);

    // Keep the selected row visible while arrowing through a long list:
    // selection can move past the popover's viewport, and previously the
    // highlight simply left the screen. `block: 'nearest'` scrolls the
    // popover (not the page) just enough to reveal the row.
    useEffect(() => {
      if (slashMatches.length === 0) return;
      const row = slashRowRefs.current[slashIndex];
      if (row) {
        row.scrollIntoView({ block: 'nearest' });
      }
    }, [slashIndex, slashMatches.length]);

    const attachFiles = (fileList: FileList | null) => {
      if (!fileList) return;
      Array.from(fileList).forEach((file) => {
        if (!file.type.startsWith('image/')) return;
        const reader = new FileReader();
        reader.onload = () => {
          const result = reader.result;
          if (typeof result === 'string' && result.startsWith('data:image/')) {
            setImages((prev) => [...prev, result].slice(0, 6));
          }
        };
        reader.readAsDataURL(file);
      });
    };

    const handlePaste = (e: React.ClipboardEvent<HTMLTextAreaElement>) => {
      const items = e.clipboardData?.items;
      if (!items) return;
      for (let i = 0; i < items.length; i++) {
        const item = items[i];
        if (item.type.startsWith('image/')) {
          const file = item.getAsFile();
          if (file) {
            e.preventDefault();
            const reader = new FileReader();
            reader.onload = () => {
              if (typeof reader.result === 'string') {
                setImages((prev) => [...prev, reader.result as string].slice(0, 6));
              }
            };
            reader.readAsDataURL(file);
          }
        }
      }
    };

    const submit = (sendMode?: 'steer' | 'queue' | 'continue') => {
      const text = input.trim();
      if ((!text && images.length === 0) || !sessionId) return;

      if (text.startsWith('/') && onSlashCommand(text, images)) {
        setInput('');
        setImages([]);
        setSlashDismissed(false);
        return;
      }

      const imgs = images.length > 0 ? [...images] : undefined;
      setInput('');
      setImages([]);
      setSlashDismissed(false);
      onSend(text, imgs, sendMode);
    };

    const applySlashPick = (item: SlashItem) => {
      if (item.prefill) {
        setInput(item.prefill);
        setSlashDismissed(true);
        requestAnimationFrame(() => {
          if (textareaRef.current) {
            textareaRef.current.focus();
            const len = item.prefill?.length ?? 0;
            textareaRef.current.setSelectionRange(len, len);
          }
        });
      } else if (item.hasArg) {
        setInput(`${item.cmd} `);
        setSlashDismissed(true);
        textareaRef.current?.focus();
      } else {
        setInput('');
        setSlashDismissed(false);
        onSlashCommand(item.cmd, images);
        setImages([]);
      }
    };

    const cycleMode = () => {
      const next: AgentMode =
        mode === 'default' ? 'work' : mode === 'work' ? 'plan' : 'default';
      onChangeMode(next);
    };

    const handleKeyDown = (e: React.KeyboardEvent<HTMLTextAreaElement>) => {
      if (e.key === 'Tab' && e.shiftKey) {
        e.preventDefault();
        cycleMode();
        return;
      }

      if (slashMatches.length > 0) {
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          setSlashIndex((i) => (i + 1) % slashMatches.length);
          return;
        }
        if (e.key === 'ArrowUp') {
          e.preventDefault();
          setSlashIndex((i) => (i - 1 + slashMatches.length) % slashMatches.length);
          return;
        }
        if (e.key === 'Tab') {
          e.preventDefault();
          const chosen = slashMatches[slashIndex];
          if (chosen) applySlashPick(chosen);
          return;
        }
        if (e.key === 'Escape') {
          e.preventDefault();
          setSlashDismissed(true);
          return;
        }
        if (e.key === 'Enter' && !e.shiftKey) {
          e.preventDefault();
          const chosen = slashMatches[slashIndex];
          if (chosen) applySlashPick(chosen);
          return;
        }
      }

      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        if (turnRunning && (e.ctrlKey || e.metaKey)) {
          submit('queue');
        } else {
          submit(turnRunning ? 'steer' : undefined);
        }
      }
    };

    useEffect(() => {
      return () => {
        recognitionRef.current?.stop();
      };
    }, []);

    const toggleDictation = () => {
      if (dictating) {
        recognitionRef.current?.stop();
        recognitionRef.current = null;
        setDictating(false);
        return;
      }
      const win = window as unknown as {
        SpeechRecognition?: new () => {
          continuous: boolean;
          interimResults: boolean;
          lang: string;
          onresult: ((ev: { results: ArrayLike<ArrayLike<{ transcript: string }>> }) => void) | null;
          onerror: (() => void) | null;
          onend: (() => void) | null;
          start: () => void;
          stop: () => void;
        };
        webkitSpeechRecognition?: new () => {
          continuous: boolean;
          interimResults: boolean;
          lang: string;
          onresult: ((ev: { results: ArrayLike<ArrayLike<{ transcript: string }>> }) => void) | null;
          onerror: (() => void) | null;
          onend: (() => void) | null;
          start: () => void;
          stop: () => void;
        };
      };
      const SpeechRec = win.SpeechRecognition || win.webkitSpeechRecognition;
      if (!SpeechRec) {
        onNotify?.('Browser speech recognition is unavailable here — type or use `luna voice`.', 'info');
        return;
      }
      const rec = new SpeechRec();
      rec.continuous = false;
      rec.interimResults = false;
      rec.lang = 'en-US';
      rec.onresult = (ev) => {
        let spoken = '';
        for (let i = 0; i < ev.results.length; i++) {
          spoken += ev.results[i]?.[0]?.transcript || '';
        }
        const clean = spoken.trim();
        if (clean) {
          setInput((prev) => (prev.trim() ? `${prev.trim()} ${clean}` : clean));
          textareaRef.current?.focus();
        }
      };
      rec.onerror = () => {
        setDictating(false);
        recognitionRef.current = null;
      };
      rec.onend = () => {
        setDictating(false);
        recognitionRef.current = null;
      };
      recognitionRef.current = rec;
      setDictating(true);
      rec.start();
    };

    const toggleSlashLauncher = () => {
      if (input.startsWith('/') && !slashDismissed) {
        setInput('');
        setSlashDismissed(false);
      } else {
        setInput('/');
        setSlashDismissed(false);
      }
      requestAnimationFrame(() => textareaRef.current?.focus());
    };

    const pct =
      contextWindow > 0 ? Math.min(100, Math.round((contextTokens / contextWindow) * 100)) : 0;

    return (
      <div
        className={landingMode ? 'composer-region composer-region-landing' : 'composer-region'}
        onDragOver={(e) => e.preventDefault()}
        onDrop={(e) => {
          e.preventDefault();
          attachFiles(e.dataTransfer.files);
        }}
      >
        <div className="composer-anchor">
          {slashMatches.length > 0 && (
            <div
              ref={slashListRef}
              className="slash-popover"
              role="listbox"
              aria-label="Slash commands"
              onWheel={(e) => {
                // Wheel over the popover scrolls the list, not the chat
                // behind it (and never bubbles to the page scroller).
                e.stopPropagation();
              }}
            >
              {slashMatches.map((item, idx) => (
                <button
                  key={`${item.category}:${item.cmd}`}
                  ref={(el) => {
                    slashRowRefs.current[idx] = el;
                  }}
                  type="button"
                  role="option"
                  aria-selected={idx === slashIndex}
                  className={`slash-row ${idx === slashIndex ? 'active' : ''}`}
                  onMouseEnter={() => setSlashIndex(idx)}
                  onClick={() => applySlashPick(item)}
                >
                  <span className="slash-row-cmd">{item.cmd}</span>
                  <span className="slash-row-desc">{item.desc}</span>
                  {item.category !== 'command' && (
                    <span className="slash-row-tag">{item.category}</span>
                  )}
                </button>
              ))}
            </div>
          )}

          <div
            className={`composer-shell ${mode === 'plan' ? 'composer-shell-plan' : ''} ${
              turnRunning ? 'composer-streaming luna-wave-active' : ''
            } ${expandedEditor ? 'composer-expanded-overlay' : ''}`}
          >
            {images.length > 0 && (
              <div className="composer-attachments">
                {images.map((src, idx) => (
                  <div key={idx} className="attachment-thumb">
                    <img src={src} alt={`Attachment ${idx + 1}`} />
                    <button
                      type="button"
                      className="attachment-remove"
                      onClick={() => setImages((prev) => prev.filter((_, i) => i !== idx))}
                      aria-label="Remove attachment"
                    >
                      <X size={11} />
                    </button>
                  </div>
                ))}
              </div>
            )}

            <textarea
              ref={textareaRef}
              className="composer-textarea"
              placeholder={
                !sessionId
                  ? 'Select or start a conversation first'
                  : turnRunning
                  ? 'Steer this turn, queue next message, or type /…'
                  : 'Message Luna, paste an image, or type / for commands...'
              }
              disabled={!sessionId}
              value={input}
              onChange={(e) => {
                setInput(e.target.value);
                setSlashDismissed(false);
              }}
              onKeyDown={handleKeyDown}
              onPaste={handlePaste}
              rows={1}
            />

            <div className="composer-footer">
              <div className="composer-meta">
                <input
                  ref={fileInputRef}
                  type="file"
                  accept="image/*"
                  multiple
                  hidden
                  onChange={(e) => {
                    attachFiles(e.target.files);
                    e.target.value = '';
                  }}
                />
                <button
                  type="button"
                  className="composer-tool-btn"
                  disabled={!sessionId}
                  onClick={() => fileInputRef.current?.click()}
                  title="Attach image (or paste/drop)"
                  aria-label="Attach image"
                >
                  <Plus size={16} />
                </button>

                <button
                  type="button"
                  className="composer-tool-btn"
                  disabled={!sessionId}
                  onClick={toggleSlashLauncher}
                  title="Slash commands & templates (/)"
                  aria-label="Slash commands"
                >
                  <SquarePen size={14} />
                </button>

                <div className="composer-thinking-wrap" ref={thinkingRef}>
                  <button
                    type="button"
                    className={`composer-tool-btn ${reasoningEffort && reasoningEffort !== 'off' ? 'composer-tool-btn-active' : ''}`}
                    disabled={!sessionId}
                    aria-label="Reasoning effort"
                    aria-haspopup="listbox"
                    aria-expanded={thinkingOpen}
                    title={`Thinking effort: ${EFFORTS.find((ef) => ef.value === (reasoningEffort || 'off'))?.label || 'Off'}`}
                    onClick={() => setThinkingOpen((open) => !open)}
                  >
                    <Brain size={14} />
                    {reasoningEffort && reasoningEffort !== 'off' && (
                      <span className="composer-effort-label">
                        {EFFORTS.find((ef) => ef.value === reasoningEffort)?.label}
                      </span>
                    )}
                  </button>
                  {thinkingOpen && (
                    <div className="thinking-menu" role="listbox" aria-label="Thinking effort">
                      {EFFORTS.map((ef) => (
                        <button
                          key={ef.value}
                          type="button"
                          role="option"
                          aria-selected={(reasoningEffort || 'off') === ef.value}
                          className={`thinking-option ${(reasoningEffort || 'off') === ef.value ? 'selected' : ''}`}
                          onClick={() => {
                            onChangeReasoning(ef.value === 'off' ? null : ef.value);
                            setThinkingOpen(false);
                          }}
                        >
                          {ef.label}
                        </button>
                      ))}
                    </div>
                  )}
                </div>

                {!landingMode && (
                  <button
                    type="button"
                    className={`composer-ghost-pill composer-mode-pill mode-pill-${mode}`}
                    onClick={cycleMode}
                    title="Click or press Shift+Tab to switch working mode (Default / Work / Plan)"
                  >
                    <span className={`mode-dot mode-dot-${mode}`} />
                    <span className="composer-mode-label">{mode === 'default' ? 'Default' : mode === 'work' ? 'Work' : 'Plan'}</span>
                  </button>
                )}

                {!landingMode && onSetApprovals && (
                  <button
                    type="button"
                    className="composer-ghost-pill composer-approvals-pill"
                    onClick={() => onSetApprovals(!(approvalsEnabled ?? true))}
                    title="Toggle approval prompts for this session (independent of working mode)"
                  >
                    <span className="composer-approvals-label">{approvalsEnabled === false ? 'Approvals off' : 'Approvals on'}</span>
                  </button>
                )}

                <TokenHarborUsage provider={provider} model={model} onOpenUsage={onOpenUsage} />

                {contextWindow > 0 && contextTokens > 0 && (
                  <button
                    type="button"
                    className="composer-ghost-pill composer-ctx-pill tabular-nums"
                    onClick={onOpenUsage}
                    title={`Context: ${contextTokens.toLocaleString()} / ${contextWindow.toLocaleString()} tokens (${pct}%)`}
                  >
                    <span>
                      {formatCompactTokens(contextTokens)}/{formatCompactTokens(contextWindow)}
                    </span>
                    <span className={pct >= 75 ? 'text-warning' : 'text-muted'}>({pct}%)</span>
                  </button>
                )}

                {queuedCount > 0 && (
                  <span
                    className="composer-queued-badge tabular-nums"
                    data-count={queuedCount}
                    title={`${queuedCount} queued`}
                  >
                    {queuedCount} queued
                  </span>
                )}
              </div>

              <div className="composer-actions">
                <button
                  type="button"
                  className="composer-model-pill-btn"
                  onClick={(e) => onOpenModelPicker(e.currentTarget.getBoundingClientRect())}
                  title={`${provider || 'default'} / ${model || 'default'} — click to switch model`}
                >
                  <span className="composer-model-name">{shortModelLabel(model, provider)}</span>
                  <ChevronDown size={13} className="composer-model-chevron" />
                </button>

                {input.trim().length > 0 && (
                  <span
                    className="composer-token-estimate tabular-nums"
                    title="Rough token estimate for current draft"
                  >
                    ~{Math.max(1, Math.round(input.length / 4))} tok
                  </span>
                )}

                <button
                  type="button"
                  className="composer-tool-btn"
                  disabled={!sessionId}
                  onClick={() => setExpandedEditor((v) => !v)}
                  title={expandedEditor ? 'Collapse editor (Ctrl+Shift+E)' : 'Expand editor (Ctrl+Shift+E)'}
                  aria-label="Toggle expanded editor"
                >
                  {expandedEditor ? <Minimize2 size={14} /> : <Maximize2 size={14} />}
                </button>

                <button
                  type="button"
                  className={`composer-tool-btn ${dictating ? 'composer-mic-live' : ''}`}
                  disabled={!sessionId}
                  onClick={toggleDictation}
                  title={dictating ? 'Stop voice dictation' : 'Voice input'}
                  aria-label={dictating ? 'Stop voice dictation' : 'Voice input'}
                >
                  {dictating ? <MicOff size={15} /> : <Mic size={15} />}
                </button>

                {turnRunning ? (
                  <>
                    {(input.trim() || images.length > 0) && (
                      <>
                        <button
                          type="button"
                          className="composer-run-btn composer-queue-btn"
                          onClick={() => submit('queue')}
                          title="Queue for next turn (Ctrl+Enter)"
                        >
                          <ListPlus size={13} />
                          <span className="composer-run-label">Queue</span>
                        </button>
                        <button
                          type="button"
                          className="composer-run-btn composer-run-btn-accent composer-steer-btn"
                          onClick={() => submit('steer')}
                          title="Steer active turn (Enter)"
                        >
                          <CornerDownRight size={13} />
                          <span className="composer-run-label">Steer</span>
                        </button>
                      </>
                    )}
                    <button
                      type="button"
                      className="send-circle send-circle-stop"
                      onClick={onInterrupt}
                      title="Stop generating"
                      aria-label="Stop generating"
                    >
                      <Square size={13} fill="currentColor" />
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    className="send-circle"
                    onClick={() => submit()}
                    disabled={!sessionId || (!input.trim() && images.length === 0)}
                    title="Send message"
                    aria-label="Send message"
                  >
                    <ArrowUp size={16} />
                  </button>
                )}
              </div>
            </div>
          </div>
        </div>
      </div>
    );
  }
);
