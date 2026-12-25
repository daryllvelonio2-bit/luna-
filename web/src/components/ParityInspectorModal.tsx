import React, { useCallback, useEffect, useState } from 'react';
import {
  X,
  RefreshCw,
  Save,
  Copy,
  Check,
  Trash2,
  Smartphone,
  GitCompare,
  Plug,
  Webhook,
  Sparkles,
  Brain,
  Palette,
} from 'lucide-react';
import { api } from '../api';
import { copyToClipboard } from './MarkdownContent';

export type ParityTab =
  | 'diff'
  | 'mcp'
  | 'hooks'
  | 'skills'
  | 'pair'
  | 'kg'
  | 'theme';

export type ContentWidthMode = 'focused' | 'balanced' | 'wide' | 'full';
export type WebThemeMode = 'dark' | 'light' | 'transparent';
export type WebThemeVariant = 'default' | 'colourful';

interface WaveUiSettings {
  color: string;
  strength: number;
  duration: number;
  angle: number;
  direction: 'normal' | 'reverse' | 'alternate';
  size: number;
}

interface ParityInspectorModalProps {
  isOpen: boolean;
  initialTab: ParityTab;
  sessionId: string | null;
  onClose: () => void;
  onNotify: (msg: string) => void;
  themeMode: WebThemeMode;
  onSetThemeMode: (mode: WebThemeMode) => void;
  themeVariant: WebThemeVariant;
  onSetThemeVariant: (variant: WebThemeVariant) => void;
  contentWidth: ContentWidthMode;
  onSetContentWidth: (w: ContentWidthMode) => void;
  waveSettings: WaveUiSettings;
  onChangeWaveSettings: (next: WaveUiSettings) => void;
}

const WAVE_PRESETS: Array<{ name: string; wave: WaveUiSettings }> = [
  {
    name: 'Frost Water',
    wave: { color: '255, 255, 255', strength: 0.16, duration: 2.8, angle: 108, direction: 'normal', size: 260 },
  },
  {
    name: 'Ocean Flow',
    wave: { color: '125, 211, 252', strength: 0.22, duration: 3.1, angle: 112, direction: 'normal', size: 280 },
  },
  {
    name: 'Coral Pulse',
    wave: { color: '255, 138, 101', strength: 0.2, duration: 2.5, angle: 104, direction: 'alternate', size: 240 },
  },
  {
    name: 'Emerald Tide',
    wave: { color: '110, 231, 183', strength: 0.18, duration: 3.4, angle: 116, direction: 'normal', size: 290 },
  },
  {
    name: 'Reverse Silk',
    wave: { color: '240, 245, 255', strength: 0.2, duration: 2.6, angle: 74, direction: 'reverse', size: 250 },
  },
];

const TABS: Array<{ id: ParityTab; label: string; icon: React.ReactNode }> = [
  { id: 'theme', label: 'Theme & Wave Studio', icon: <Palette size={14} /> },
  { id: 'diff', label: 'Session Diff', icon: <GitCompare size={14} /> },
  { id: 'mcp', label: 'MCP & Tools', icon: <Plug size={14} /> },
  { id: 'hooks', label: 'Hooks', icon: <Webhook size={14} /> },
  { id: 'skills', label: 'Skills', icon: <Sparkles size={14} /> },
  { id: 'kg', label: 'Memory KG', icon: <Brain size={14} /> },
  { id: 'pair', label: 'Mobile Pair', icon: <Smartphone size={14} /> },
];

export const ParityInspectorModal: React.FC<ParityInspectorModalProps> = ({
  isOpen,
  initialTab,
  sessionId,
  onClose,
  onNotify,
  themeMode,
  onSetThemeMode,
  themeVariant,
  onSetThemeVariant,
  contentWidth,
  onSetContentWidth,
  waveSettings,
  onChangeWaveSettings,
}) => {
  const [tab, setTab] = useState<ParityTab>(initialTab);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const [diffTurns, setDiffTurns] = useState<Array<Record<string, unknown>>>([]);
  const [mcpServers, setMcpServers] = useState<Array<Record<string, unknown>>>([]);
  const [mcpTools, setMcpTools] = useState<Array<Record<string, unknown>>>([]);
  const [hooks, setHooks] = useState<Array<Record<string, unknown>>>([]);
  const [skills, setSkills] = useState<Array<Record<string, unknown>>>([]);
  const [pairingData, setPairingData] = useState<Record<string, unknown> | null>(null);
  const [devices, setDevices] = useState<Array<Record<string, unknown>>>([]);
  const [kgStats, setKgStats] = useState<Record<string, unknown> | null>(null);
  const [journalText, setJournalText] = useState('');
  const [appearancePath, setAppearancePath] = useState('~/.luna/appearance.yaml');
  const [appearanceYaml, setAppearanceYaml] = useState('');
  const [copiedId, setCopiedId] = useState<string | null>(null);

  useEffect(() => {
    if (isOpen) setTab(initialTab);
  }, [isOpen, initialTab]);

  const loadTab = useCallback(
    async (active: ParityTab) => {
      setLoading(true);
      setError(null);
      try {
        if (active === 'diff') {
          if (!sessionId) {
            setDiffTurns([]);
          } else {
            const res = await api.getSessionDiff(sessionId);
            setDiffTurns(res.turns || []);
          }
        } else if (active === 'mcp') {
          const [s, t] = await Promise.all([api.getMcpServers(), api.getMcpTools()]);
          setMcpServers(s.servers || []);
          setMcpTools(t.tools || []);
        } else if (active === 'hooks') {
          const res = await api.getHooks();
          setHooks(res.hooks || []);
        } else if (active === 'skills') {
          const res = await api.getSkillsCatalog();
          setSkills(res.skills || []);
        } else if (active === 'pair') {
          const res = await api.listMobileDevices();
          const list = Array.isArray(res.devices) ? (res.devices as Array<Record<string, unknown>>) : [];
          setDevices(list);
        } else if (active === 'kg') {
          const [st, j] = await Promise.all([
            api.getMemoryKgStats().catch(() => null),
            api.getMemoryJournal().catch(() => ({ content: '' })),
          ]);
          setKgStats(st);
          setJournalText(String((j as Record<string, unknown>)?.content || ''));
        } else if (active === 'theme') {
          const res = await api.getAppearance();
          setAppearancePath(res.path || '~/.luna/appearance.yaml');
          setAppearanceYaml(res.yaml || '');
        }
      } catch (e) {
        setError(String(e));
      } finally {
        setLoading(false);
      }
    },
    [sessionId]
  );

  useEffect(() => {
    if (isOpen) loadTab(tab);
  }, [isOpen, tab, loadTab]);

  if (!isOpen) return null;

  const markCopied = (key: string, text: string) => {
    copyToClipboard(text)
      .then(() => {
        setCopiedId(key);
        setTimeout(() => setCopiedId(null), 1400);
      })
      .catch(() => {});
  };

  const handleSaveAppearance = async () => {
    try {
      await api.saveAppearance(appearanceYaml);
      onNotify(`Saved external appearance to ${appearancePath} (TUI auto-reloads in ~1s).`);
    } catch (e) {
      setError(String(e));
    }
  };

  const handleSyncWaveToYaml = () => {
    const dirMap: Record<WaveUiSettings['direction'], string> = {
      normal: 'left_to_right',
      reverse: 'right_to_left',
      alternate: 'ping_pong',
    };
    const [r, g, b] = waveSettings.color.split(',').map((v) => Number(v.trim()) || 255);
    const hex = `#${[r, g, b].map((n) => n.toString(16).padStart(2, '0')).join('')}`;
    const generated = `# Luna external appearance & animation configuration
animations:
  tick_ms: 50
  wave:
    enabled: true
    direction: ${dirMap[waveSettings.direction]}
    color: "${hex}"
    bg_strength: ${waveSettings.strength.toFixed(2)}
    width: ${(waveSettings.size / 34).toFixed(1)}
    slant: ${((waveSettings.angle - 90) / 10).toFixed(1)}
`;
    setAppearanceYaml(generated);
    onNotify('Updated YAML preview from sliders — click Save to write ~/.luna/appearance.yaml');
  };

  return (
    <div
      className="modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-label="Luna Inspector & Theme Studio"
      onClick={onClose}
    >
      <div className="modal-panel parity-modal" onClick={(e) => e.stopPropagation()}>
        <div className="modal-header" style={{ padding: '14px 16px' }}>
          <span className="modal-title">Inspector &amp; Theme Studio</span>
          <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
            <button
              type="button"
              className="header-chip-btn"
              onClick={() => loadTab(tab)}
              disabled={loading}
            >
              <RefreshCw size={12} />
              <span>Refresh</span>
            </button>
            <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
              <X size={16} />
            </button>
          </div>
        </div>

        <div className="parity-tabs">
          {TABS.map((t) => (
            <button
              key={t.id}
              type="button"
              className={`header-chip-btn ${tab === t.id ? 'active' : ''}`}
              onClick={() => setTab(t.id)}
            >
              {t.icon}
              <span>{t.label}</span>
            </button>
          ))}
        </div>

        <div className="parity-body">
          {error && (
            <div className="md-callout md-callout-caution" style={{ margin: 0 }}>
              <div className="md-callout-title">Error</div>
              <p>{error}</p>
            </div>
          )}

          {tab === 'theme' && (
            <>
              <div className="wave-preview-box luna-wave-active">
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <strong style={{ fontSize: 13.5 }}>Live Full-Box Water-Wave Preview</strong>
                  <span className="header-kbd">{waveSettings.direction} · {waveSettings.duration.toFixed(1)}s</span>
                </div>
                <span style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
                  Running tool card · smooth true-color Gaussian wave flowing cleanly with zero blocky characters.
                </span>
              </div>

              <div className="theme-studio-grid">
                <label className="theme-studio-field">
                  <span>Theme Mode (TUI Parity)</span>
                  <div style={{ display: 'flex', gap: 6 }}>
                    {(['dark', 'light', 'transparent'] as WebThemeMode[]).map((m) => (
                      <button
                        key={m}
                        type="button"
                        className={`header-chip-btn ${themeMode === m ? 'active' : ''}`}
                        onClick={() => onSetThemeMode(m)}
                      >
                        {m}
                      </button>
                    ))}
                  </div>
                </label>

                <label className="theme-studio-field">
                  <span>Accent Variant</span>
                  <div style={{ display: 'flex', gap: 6 }}>
                    {(['default', 'colourful'] as WebThemeVariant[]).map((v) => (
                      <button
                        key={v}
                        type="button"
                        className={`header-chip-btn ${themeVariant === v ? 'active' : ''}`}
                        onClick={() => onSetThemeVariant(v)}
                      >
                        {v}
                      </button>
                    ))}
                  </div>
                </label>

                <label className="theme-studio-field">
                  <span>Screen Width Mode</span>
                  <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                    {(['focused', 'balanced', 'wide', 'full'] as ContentWidthMode[]).map((w) => (
                      <button
                        key={w}
                        type="button"
                        className={`header-chip-btn ${contentWidth === w ? 'active' : ''}`}
                        onClick={() => onSetContentWidth(w)}
                      >
                        {w}
                      </button>
                    ))}
                  </div>
                </label>
              </div>

              <div>
                <div style={{ fontSize: 11.5, color: 'var(--text-muted)', marginBottom: 6 }}>
                  1-Click Wave Presets
                </div>
                <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }}>
                  {WAVE_PRESETS.map((p) => (
                    <button
                      key={p.name}
                      type="button"
                      className="header-chip-btn"
                      onClick={() => onChangeWaveSettings(p.wave)}
                    >
                      {p.name}
                    </button>
                  ))}
                </div>
              </div>

              <div className="theme-studio-grid">
                <label className="theme-studio-field">
                  <span>Wave Strength ({waveSettings.strength.toFixed(2)})</span>
                  <input
                    type="range"
                    min="0.05"
                    max="0.75"
                    step="0.01"
                    value={waveSettings.strength}
                    onChange={(e) =>
                      onChangeWaveSettings({ ...waveSettings, strength: Number(e.target.value) })
                    }
                  />
                </label>
                <label className="theme-studio-field">
                  <span>Speed / Duration ({waveSettings.duration.toFixed(1)}s)</span>
                  <input
                    type="range"
                    min="1.2"
                    max="6.0"
                    step="0.1"
                    value={waveSettings.duration}
                    onChange={(e) =>
                      onChangeWaveSettings({ ...waveSettings, duration: Number(e.target.value) })
                    }
                  />
                </label>
                <label className="theme-studio-field">
                  <span>Slant Angle ({waveSettings.angle}°)</span>
                  <input
                    type="range"
                    min="65"
                    max="125"
                    step="1"
                    value={waveSettings.angle}
                    onChange={(e) =>
                      onChangeWaveSettings({ ...waveSettings, angle: Number(e.target.value) })
                    }
                  />
                </label>
                <label className="theme-studio-field">
                  <span>Direction</span>
                  <div style={{ display: 'flex', gap: 6 }}>
                    {(
                      [
                        ['normal', 'L → R'],
                        ['reverse', 'R → L'],
                        ['alternate', 'Ping-Pong'],
                      ] as const
                    ).map(([val, label]) => (
                      <button
                        key={val}
                        type="button"
                        className={`header-chip-btn ${waveSettings.direction === val ? 'active' : ''}`}
                        onClick={() => onChangeWaveSettings({ ...waveSettings, direction: val })}
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                </label>
              </div>

              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                    External file: <code>{appearancePath}</code>
                  </span>
                  <div style={{ display: 'flex', gap: 6 }}>
                    <button type="button" className="header-chip-btn" onClick={handleSyncWaveToYaml}>
                      Generate from Sliders
                    </button>
                    <button type="button" className="header-chip-btn active" onClick={handleSaveAppearance}>
                      <Save size={12} />
                      <span>Save to File</span>
                    </button>
                  </div>
                </div>
                <textarea
                  className="theme-studio-yaml"
                  value={appearanceYaml}
                  onChange={(e) => setAppearanceYaml(e.target.value)}
                  placeholder="# Edit ~/.luna/appearance.yaml directly — changes apply without recompiling Rust."
                />
              </div>
            </>
          )}

          {tab === 'diff' && (
            <>
              {!sessionId && <p style={{ color: 'var(--text-muted)' }}>Open a conversation to inspect diffs.</p>}
              {sessionId && diffTurns.length === 0 && !loading && (
                <p style={{ color: 'var(--text-muted)' }}>No recorded checkpoint file diffs in this session yet.</p>
              )}
              {diffTurns.map((turn, ti) => {
                const files = Array.isArray(turn.files) ? (turn.files as Array<Record<string, unknown>>) : [];
                return (
                  <div key={ti} style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                    <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                      Turn {ti + 1} · {String(turn.stat || '')}
                    </div>
                    {files.map((f, fi) => {
                      const patch = String(f.diff || f.patch || '');
                      return (
                        <div key={fi} className="diff-file-card">
                          <div className="diff-file-header">
                            <span>{String(f.path || 'file')}</span>
                            <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                              <span style={{ color: 'var(--syntax-add)' }}>+{String(f.additions ?? 0)}</span>
                              <span style={{ color: 'var(--syntax-del)' }}>-{String(f.deletions ?? 0)}</span>
                              {patch && (
                                <button
                                  type="button"
                                  className="md-copy-btn"
                                  onClick={() => markCopied(`diff-${ti}-${fi}`, patch)}
                                >
                                  {copiedId === `diff-${ti}-${fi}` ? <Check size={11} /> : <Copy size={11} />}
                                </button>
                              )}
                            </div>
                          </div>
                          {patch && (
                            <pre className="diff-patch-pre">
                              {patch.split('\n').map((ln, li) => {
                                const cls = ln.startsWith('+') && !ln.startsWith('+++')
                                  ? 'add'
                                  : ln.startsWith('-') && !ln.startsWith('---')
                                  ? 'del'
                                  : ln.startsWith('@@')
                                  ? 'hunk'
                                  : '';
                                return (
                                  <div key={li} className={`diff-patch-line ${cls}`}>
                                    {ln}
                                  </div>
                                );
                              })}
                            </pre>
                          )}
                        </div>
                      );
                    })}
                  </div>
                );
              })}
            </>
          )}

          {tab === 'mcp' && (
            <>
              <h4 style={{ fontSize: 13 }}>MCP Servers ({mcpServers.length})</h4>
              {mcpServers.length === 0 ? (
                <p style={{ color: 'var(--text-muted)' }}>No MCP servers configured.</p>
              ) : (
                mcpServers.map((s, idx) => (
                  <div key={idx} className="diff-file-card" style={{ padding: 12 }}>
                    <strong>{String(s.name || s.id || `server-${idx}`)}</strong>
                    <div style={{ fontSize: 12, color: 'var(--text-muted)', marginTop: 4 }}>
                      {String(s.command || s.url || JSON.stringify(s))}
                    </div>
                  </div>
                ))
              )}
              <h4 style={{ fontSize: 13, marginTop: 8 }}>MCP Tools ({mcpTools.length})</h4>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                {mcpTools.map((t, idx) => (
                  <div key={idx} className="diff-file-card" style={{ padding: 10 }}>
                    <code style={{ color: 'var(--syntax-fn)' }}>{String(t.name || '')}</code>
                    <div style={{ fontSize: 12, color: 'var(--text-secondary)', marginTop: 2 }}>
                      {String(t.description || '')}
                    </div>
                  </div>
                ))}
              </div>
            </>
          )}

          {tab === 'hooks' && (
            <>
              <h4 style={{ fontSize: 13 }}>Registered Hooks ({hooks.length})</h4>
              {hooks.length === 0 ? (
                <p style={{ color: 'var(--text-muted)' }}>No hooks registered.</p>
              ) : (
                hooks.map((h, idx) => (
                  <div key={idx} className="diff-file-card" style={{ padding: 10 }}>
                    <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                      <span className="job-result-badge ok">{String(h.event || '')}</span>
                      <code>{String(h.matcher || '*')}</code>
                    </div>
                    <div style={{ fontFamily: 'var(--font-mono)', fontSize: 12, marginTop: 4 }}>
                      {String(h.command || '')}
                    </div>
                  </div>
                ))
              )}
            </>
          )}

          {tab === 'skills' && (
            <>
              <h4 style={{ fontSize: 13 }}>Installed Skills ({skills.length})</h4>
              <div className="theme-studio-grid">
                {skills.map((s, idx) => (
                  <div key={idx} className="diff-file-card" style={{ padding: 12 }}>
                    <strong style={{ color: 'var(--text-primary)' }}>{String(s.name || '')}</strong>
                    <div style={{ fontSize: 12, color: 'var(--text-secondary)', marginTop: 4 }}>
                      {String(s.description || '')}
                    </div>
                  </div>
                ))}
              </div>
            </>
          )}

          {tab === 'kg' && (
            <>
              <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
                <button
                  type="button"
                  className="header-chip-btn active"
                  onClick={async () => {
                    try {
                      await api.reindexMemory();
                      onNotify('Memory store reindexed.');
                      loadTab('kg');
                    } catch (e) {
                      setError(String(e));
                    }
                  }}
                >
                  Reindex Memory
                </button>
                <button
                  type="button"
                  className="header-chip-btn"
                  onClick={async () => {
                    try {
                      await api.proposeMemoryCrosslinks();
                      onNotify('Cross-link proposal scan completed.');
                    } catch (e) {
                      setError(String(e));
                    }
                  }}
                >
                  Propose Cross-Links
                </button>
              </div>
              {kgStats && (
                <pre className="diff-patch-pre diff-file-card" style={{ padding: 12 }}>
                  {JSON.stringify(kgStats, null, 2)}
                </pre>
              )}
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>Memory Journal</span>
                  <button
                    type="button"
                    className="header-chip-btn"
                    onClick={async () => {
                      try {
                        await api.writeMemoryJournal(journalText);
                        onNotify('Saved memory journal.');
                      } catch (e) {
                        setError(String(e));
                      }
                    }}
                  >
                    <Save size={12} /> Save Journal
                  </button>
                </div>
                <textarea
                  className="theme-studio-yaml"
                  style={{ minHeight: 160 }}
                  value={journalText}
                  onChange={(e) => setJournalText(e.target.value)}
                />
              </div>
            </>
          )}

          {tab === 'pair' && (
            <>
              <div style={{ display: 'flex', gap: 8 }}>
                <button
                  type="button"
                  className="header-chip-btn active"
                  onClick={async () => {
                    try {
                      const res = await api.createMobilePairing();
                      setPairingData(res);
                      onNotify('Generated mobile pairing code.');
                    } catch (e) {
                      setError(String(e));
                    }
                  }}
                >
                  <Smartphone size={13} /> Generate Pairing Code
                </button>
              </div>
              {pairingData && (
                <pre className="diff-patch-pre diff-file-card" style={{ padding: 12 }}>
                  {JSON.stringify(pairingData, null, 2)}
                </pre>
              )}
              <h4 style={{ fontSize: 13 }}>Paired Devices ({devices.length})</h4>
              {devices.length === 0 ? (
                <p style={{ color: 'var(--text-muted)' }}>No paired mobile devices.</p>
              ) : (
                devices.map((d, idx) => {
                  const id = String(d.id || d.device_id || idx);
                  return (
                    <div
                      key={id}
                      className="diff-file-card"
                      style={{
                        padding: 10,
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                      }}
                    >
                      <span>{String(d.name || id)}</span>
                      <button
                        type="button"
                        className="header-chip-btn"
                        onClick={async () => {
                          await api.revokeMobileDevice(id);
                          loadTab('pair');
                        }}
                      >
                        <Trash2 size={12} /> Revoke
                      </button>
                    </div>
                  );
                })
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
};
