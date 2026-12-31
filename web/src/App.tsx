import React, { useState, useEffect, useCallback, useRef, useMemo, lazy, Suspense } from 'react';
import { api, DecisionModelNotConfiguredError } from './api';
import type {
  AgentMode,
  ApprovalRequestPayload,
  ArtifactInfo,
  AutoCompactSettings,
  ClarifyRequestPayload,
  DisplaySettings,
  FeatureFlags,
  GoalStatus,
  GuiSessionItem,
  McpServerSummary,
  ModelScope,
  ModelTarget,
  PluginAgentEntry,
  PluginSummary,
  ProviderInfo,
  RotationStrategy,
  ScheduleTask,
  SkillSummary,
  SubagentProgressInfo,
  SudoRequestPayload,
  TodoItem,
  TranscriptMessageDto,
  UpdateCheckResponse,
  WorkerProfile,
} from './types';
import { Sidebar } from './components/Sidebar';
import { ChatView, parseTodoLines, type TodoLine } from './components/ChatView';
import type { SidePanelDoc, SidePanelTab } from './components/SidePanel';
import { UpdateAvailableModal } from './components/UpdateAvailableModal';
const AutomationsView = lazy(() =>
  import('./components/AutomationsView').then((m) => ({ default: m.AutomationsView })),
);
const PluginsView = lazy(() =>
  import('./components/PluginsView').then((m) => ({ default: m.PluginsView })),
);
const MemoryNotesView = lazy(() =>
  import('./components/MemoryNotesView').then((m) => ({ default: m.MemoryNotesView })),
);
const TeamView = lazy(() =>
  import('./components/TeamView').then((m) => ({ default: m.TeamView })),
);
const SettingsModal = lazy(() =>
  import('./components/SettingsModal').then((m) => ({ default: m.SettingsModal })),
);
const ModelPickerModal = lazy(() =>
  import('./components/ModelPickerModal').then((m) => ({ default: m.ModelPickerModal })),
);
const ParityInspectorModal = lazy(() =>
  import('./components/ParityInspectorModal').then((m) => ({ default: m.ParityInspectorModal })),
);
import { WorkspaceModal } from './components/WorkspaceModal';
import { SkillPinModal } from './components/SkillPinModal';
import { DecisionModelGateModal } from './components/DecisionModelGateModal';
import { SessionDrawers, type ActiveDrawerTab } from './components/SessionDrawers';
import { NARROW_QUERY, useIsNarrowViewport, useVisualViewportHeight } from './hooks/useMediaQuery';
import { CommandPalette, ShortcutsModal } from './components/CommandPalette';
import type { SettingsTab } from './components/SettingsModal';
import type {
  ContentWidthMode,
  ParityTab,
  WebThemeMode,
  WebThemeVariant,
} from './components/ParityInspectorModal';

/**
 * Raise a browser notification for a decider fallback. Permission is requested lazily (the app
 * never asks on load), and a denied permission or a browser without the API is a silent no-op —
 * the in-app popup is still the source of truth.
 */
function notifyDevice(title: string, body: string) {
  try {
    if (typeof Notification === 'undefined') return;
    const show = () => {
      if (Notification.permission !== 'granted') return;
      try {
        new Notification(title, { body, tag: 'luna-approval' });
      } catch {
        // Some browsers only allow notifications from a service worker; the popup still shows.
      }
    };
    if (Notification.permission === 'default') {
      void Notification.requestPermission().then(show).catch(() => {});
      return;
    }
    show();
  } catch {
    // Never let a notification problem break the approval prompt.
  }
}

export const App: React.FC = () => {
  const [currentTab, setCurrentTab] = useState<'chat' | 'automations' | 'plugins' | 'memories' | 'teams'>(
    'chat'
  );
  const [theme, setTheme] = useState<'dark' | 'light'>('dark');
  const [webThemeOverride, setWebThemeOverride] = useState<WebThemeMode | null>(() => {
    try {
      const v = localStorage.getItem('luna.webTheme.v1');
      return v === 'dark' || v === 'light' || v === 'transparent' ? v : null;
    } catch {
      return null;
    }
  });
  const [themeVariant, setThemeVariant] = useState<WebThemeVariant>(() => {
    try {
      const v = localStorage.getItem('luna.webVariant.v1');
      return v === 'colourful' ? 'colourful' : 'default';
    } catch {
      return 'default';
    }
  });
  const [contentWidth, setContentWidth] = useState<ContentWidthMode>(() => {
    try {
      const v = localStorage.getItem('luna.contentWidth.v1');
      return v === 'focused' || v === 'balanced' || v === 'wide' || v === 'full' ? v : 'wide';
    } catch {
      return 'wide';
    }
  });
  const [sidebarWidth, setSidebarWidth] = useState<number>(() => {
    try {
      const n = Number(localStorage.getItem('luna.sidebarWidth.v1'));
      if (!Number.isFinite(n) || n < 200 || n > 440) return 260;
      // Clamp the persisted width against the live viewport so a width saved
      // on a wide monitor can't swallow a small window on load.
      if (typeof window !== 'undefined') {
        return Math.max(200, Math.min(n, 440, Math.max(200, window.innerWidth - 280)));
      }
      return n;
    } catch {
      return 260;
    }
  });
  const [draggingSidebar, setDraggingSidebar] = useState(false);
  const [zenMode, setZenMode] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const [inspectorOpen, setInspectorOpen] = useState(false);
  const [inspectorTab, setInspectorTab] = useState<ParityTab>('theme');
  const [findOpen, setFindOpen] = useState(false);
  const [waveSettings, setWaveSettings] = useState(() => {
    const fallback = {
      color: '255, 255, 255',
      strength: 0.16,
      duration: 2.8,
      angle: 108,
      direction: 'normal' as 'normal' | 'reverse' | 'alternate',
      size: 260,
    };
    try {
      const raw = localStorage.getItem('luna.wave.v1');
      return raw ? { ...fallback, ...JSON.parse(raw) } : fallback;
    } catch {
      return fallback;
    }
  });
  const effectiveThemeMode: WebThemeMode = webThemeOverride ?? theme;
  const openInspector = useCallback((tab: ParityTab = 'theme') => {
    setInspectorTab(tab);
    setInspectorOpen(true);
  }, []);
  const cycleContentWidth = useCallback(() => {
    const order: ContentWidthMode[] = ['focused', 'balanced', 'wide', 'full'];
    setContentWidth((prev) => {
      const next = order[(order.indexOf(prev) + 1) % order.length];
      try {
        localStorage.setItem('luna.contentWidth.v1', next);
      } catch {
        // ignore quota
      }
      return next;
    });
  }, []);
  const [sidebarOpen, setSidebarOpen] = useState(() =>
    typeof window !== 'undefined'
      ? typeof window.matchMedia === 'function'
        ? !window.matchMedia(NARROW_QUERY).matches
        : window.innerWidth > 768
      : true
  );
  const isNarrowViewport = useIsNarrowViewport();
  // Publisher/consumer bridge for App-level chrome (visualViewport var).
  useVisualViewportHeight();

  // Responsive sidebar bands (items 56-70):
  //  <=768px crossing down closes the docked sidebar (overlay + scrim);
  //  crossing back up restores it. Orientation changes fire the same MQ.
  //  Zen exit at narrow widths reopens as the overlay instead of staying shut.
  const prevNarrowRef = useRef(isNarrowViewport);
  useEffect(() => {
    const wasNarrow = prevNarrowRef.current;
    prevNarrowRef.current = isNarrowViewport;
    if (wasNarrow === isNarrowViewport) return;
    if (isNarrowViewport) {
      setSidebarOpen(false);
    } else {
      setSidebarOpen(true);
    }
  }, [isNarrowViewport]);

  const prevZenRef = useRef(zenMode);
  useEffect(() => {
    const wasZen = prevZenRef.current;
    prevZenRef.current = zenMode;
    if (wasZen && !zenMode && isNarrowViewport) {
      setSidebarOpen(true);
    }
  }, [zenMode, isNarrowViewport]);

  // Overlay scrim dismissal: tap-outside (button) and Escape while narrow.
  useEffect(() => {
    if (!isNarrowViewport || !sidebarOpen || zenMode) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setSidebarOpen(false);
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [isNarrowViewport, sidebarOpen, zenMode]);

  const [isSkillPinOpen, setIsSkillPinOpen] = useState(false);
  const [globalPinnedSkills, setGlobalPinnedSkills] = useState<string[]>([]);
  // The launch-check result. Held (not just shown) so the Settings button can
  // morph Check → Download in place; the popup opens from it on app open.
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckResponse | null>(null);
  const [isUpdateModalOpen, setIsUpdateModalOpen] = useState(false);
  const [isUpdating, setIsUpdating] = useState(false);
  const [sessions, setSessions] = useState<GuiSessionItem[]>([]);
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const [composerPrefill, setComposerPrefill] = useState<string | null>(null);
  const [messages, setMessages] = useState<TranscriptMessageDto[]>([]);
  const [subagentProgress, setSubagentProgress] = useState<Record<string, SubagentProgressInfo>>({});
  const [turnRunning, setTurnRunning] = useState(false);

  const [workspaceRoot, setWorkspaceRoot] = useState('');
  const [launchWorkspaceRoot, setLaunchWorkspaceRoot] = useState('');
  const [sidebarAgents, setSidebarAgents] = useState<PluginAgentEntry[]>([]);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [defaultProvider, setDefaultProvider] = useState('opencode');
  const [defaultModel, setDefaultModel] = useState('');

  // Extended settings & session runtime state
  const [compactProvider, setCompactProvider] = useState<string | null>(null);
  const [compactModel, setCompactModel] = useState<string | null>(null);
  const [backgroundProvider, setBackgroundProvider] = useState<string | null>(null);
  const [backgroundModel, setBackgroundModel] = useState<string | null>(null);
  const [approvalProvider, setApprovalProvider] = useState<string | null>(null);
  const [approvalModel, setApprovalModel] = useState<string | null>(null);
  const [instructionsActive, setInstructionsActive] = useState(0);
  // `auto` send gate: the held message + what is still missing. Null = no gate open.
  const [decisionGate, setDecisionGate] = useState<{
    text: string;
    images?: string[];
    sendMode?: 'steer' | 'queue' | 'continue';
    needsModel: boolean;
    needsInstructions: boolean;
    draft: string;
  } | null>(null);
  const decisionGateRef = useRef<typeof decisionGate>(null);
  decisionGateRef.current = decisionGate;
  // Mirror the two "is it configured" facts so the flush callback never reads a stale count.
  const instructionsActiveRef = useRef(0);
  instructionsActiveRef.current = instructionsActive;
  const approvalModelRef = useRef<string | null>(null);
  approvalModelRef.current = approvalModel;
  const [displaySettings, setDisplaySettings] = useState<DisplaySettings>({
    block_limit: null,
    auto_collapse: true,
    auto_hide_thinking: true,
    theme: 'dark',
  });
  const [autoCompact, setAutoCompact] = useState<AutoCompactSettings>({
    enabled: true,
    threshold: 180000,
    percent: 50,
  });
  const [features, setFeatures] = useState<FeatureFlags>({
    memory: true,
    notes: true,
    skills: true,
    mcp: true,
    memory_mode: 'session',
  });
  const [workers, setWorkers] = useState<Record<string, WorkerProfile>>({});
  const [skills, setSkills] = useState<SkillSummary[]>([]);
  const [mcpServers, setMcpServers] = useState<McpServerSummary[]>([]);

  // Active session live state
  const [sessionMode, setSessionMode] = useState<AgentMode>('default');
  const prevSessionModeRef = useRef<AgentMode | null>(null);
  const sessionStateSeqRef = useRef(0);
  const [approvalsEnabled, setApprovalsEnabled] = useState(true);
  const [reasoningEffort, setReasoningEffort] = useState<string | null>(null);
  const [contextTokens, setContextTokens] = useState(0);
  const [contextWindow, setContextWindow] = useState(0);
  const [queuedCount, setQueuedCount] = useState(0);
  // Messages sent while a turn runs (steer/queue/redirect): shown instantly
  // as pending bubbles until the daemon consumes them into the transcript.
  const [pendingMessages, setPendingMessages] = useState<
    Array<{ id: string; sid: string; text: string; mode: 'steer' | 'queue' | 'redirect'; images?: string[] }>
  >([]);
  const pendingMessagesRef = useRef<typeof pendingMessages>([]);
  pendingMessagesRef.current = pendingMessages;
  // Screenshots/images recorded for the active session (metadata only). Loaded on
  // session switch, appended live on `artifact_recorded`, synced by the drawer tab.
  const [artifacts, setArtifacts] = useState<ArtifactInfo[]>([]);
  const [goal, setGoal] = useState<GoalStatus | null>(null);
  const [memoryProjectFilter, setMemoryProjectFilter] = useState<string | null>(null);

  const [pendingApproval, setPendingApproval] = useState<ApprovalRequestPayload | null>(null);
  const [pendingClarify, setPendingClarify] = useState<ClarifyRequestPayload | null>(null);
  const [pendingSudos, setPendingSudos] = useState<SudoRequestPayload[]>([]);
  const [transcriptLoading, setTranscriptLoading] = useState(false);
  const [wsConnected, setWsConnected] = useState(true);

  const [schedules, setSchedules] = useState<ScheduleTask[]>([]);
  const [plugins, setPlugins] = useState<PluginSummary[]>([]);
  const [activeChatPluginId, setActiveChatPluginId] = useState<string | null>(null);
  const [sidePanelOpen, setSidePanelOpen] = useState<boolean>(() => {
    try {
      const raw = sessionStorage.getItem('luna.sidePanel.v1');
      if (!raw) return false;
      return Boolean((JSON.parse(raw) as { open?: boolean }).open);
    } catch {
      return false;
    }
  });
  const [sidePanelTab, setSidePanelTab] = useState<SidePanelTab>(() => {
    try {
      const raw = sessionStorage.getItem('luna.sidePanel.v1');
      const tab = raw ? (JSON.parse(raw) as { tab?: SidePanelTab }).tab : undefined;
      return tab === 'browser' ||
        tab === 'tasks' ||
        tab === 'changes' ||
        tab === 'artifacts' ||
        tab === 'plugin'
        ? tab
        : 'browser';
    } catch {
      return 'browser';
    }
  });
  const [sidePanelWide, setSidePanelWide] = useState<boolean>(() => {
    try {
      const raw = sessionStorage.getItem('luna.sidePanel.v1');
      if (!raw) return false;
      return Boolean((JSON.parse(raw) as { wide?: boolean }).wide);
    } catch {
      return false;
    }
  });

  useEffect(() => {
    try {
      sessionStorage.setItem(
        'luna.sidePanel.v1',
        JSON.stringify({ open: sidePanelOpen, tab: sidePanelTab, wide: sidePanelWide }),
      );
    } catch {
      // ignore storage quota errors
    }
  }, [sidePanelOpen, sidePanelTab, sidePanelWide]);

  useEffect(() => {
    if (!activeSessionId) return;
    try {
      sessionStorage.setItem('luna.activeSessionId.v1', activeSessionId);
    } catch {
      // ignore storage quota errors
    }
  }, [activeSessionId]);
  const [sidePanelWidth, setSidePanelWidth] = useState<number | null>(() => {
    try {
      const n = Number(localStorage.getItem('luna.sidePanelWidth.v1'));
      return Number.isFinite(n) && n >= 320 ? n : null;
    } catch {
      return null;
    }
  });
  const [sidePanelDocs, setSidePanelDocs] = useState<SidePanelDoc[]>([]);
  const [activeSideDocId, setActiveSideDocId] = useState<string | null>(null);

  useEffect(() => {
    setSidePanelDocs([]);
    setActiveSideDocId(null);
  }, [activeSessionId]);

  const openSideDoc = useCallback((doc: SidePanelDoc) => {
    setSidePanelDocs((prev) => (prev.some((d) => d.id === doc.id) ? prev : [...prev, doc]));
    setActiveSideDocId(doc.id);
    setSidePanelOpen(true);
  }, []);

  const closeSideDoc = useCallback((id: string) => {
    setSidePanelDocs((prev) => {
      const next = prev.filter((d) => d.id !== id);
      setActiveSideDocId((cur) => (cur === id ? (next[next.length - 1]?.id ?? null) : cur));
      return next;
    });
  }, []);

  const setPluginPanelOpen = useCallback((open: boolean) => {
    if (open) {
      setSidePanelTab('plugin');
      setActiveSideDocId(null);
      setSidePanelOpen(true);
    } else {
      setSidePanelOpen(false);
    }
  }, []);

  const [isSettingsOpen, setIsSettingsOpen] = useState(false);
  const [settingsTab, setSettingsTab] = useState<SettingsTab>('general');
  const [isModelPickerOpen, setIsModelPickerOpen] = useState(false);
  const [modelPickerTarget, setModelPickerTarget] = useState<ModelTarget>('session');
  const [modelPickerAnchor, setModelPickerAnchor] = useState<DOMRect | null>(null);
  const [isWorkspacePickerOpen, setIsWorkspacePickerOpen] = useState(false);
  const [activeDrawer, setActiveDrawer] = useState<ActiveDrawerTab>(null);

  const [notices, setNotices] = useState<Array<{ id: string; text: string; kind: 'info' | 'err' }>>(
    []
  );

  const activeSessionIdRef = useRef<string | null>(null);
  activeSessionIdRef.current = activeSessionId;

  const messagesRef = useRef<TranscriptMessageDto[]>([]);
  messagesRef.current = messages;

  // Server pagination for the display transcript: the newest page loads first
  // (fast first paint on huge sessions); earlier pages prepend on demand via
  // the `seq` cursor ChatView reports. `hasEarlier` is true while a full page
  // came back — the store's window may add a turn-anchor row, so a short page
  // is the only certain end.
  const [hasEarlierTranscript, setHasEarlierTranscript] = useState(false);
  const loadingEarlierRef = useRef(false);
  const [loadingEarlier, setLoadingEarlier] = useState(false);

  const turnRunningRef = useRef(false);
  turnRunningRef.current = turnRunning;

  // RAF-batched streaming delta buffer
  const pendingContentDeltaRef = useRef('');
  const pendingReasoningDeltaRef = useRef('');
  const rafIdRef = useRef<number | null>(null);
  const liveToolCallsRef = useRef<Array<{ id: string; name: string }>>([]);
  const liveToolSeqRef = useRef(0);
  const optimisticQueryRef = useRef<{ sid: string; query: string } | null>(null);

  const pendingSudosRef = useRef<SudoRequestPayload[]>([]);
  pendingSudosRef.current = pendingSudos;

  const pushNotice = useCallback((text: string, kind: 'info' | 'err' = 'info') => {
    const id = `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    setNotices((prev) => [...prev.slice(-3), { id, text, kind }]);
    setTimeout(() => {
      setNotices((prev) => prev.filter((n) => n.id !== id));
    }, 6000);
  }, []);

  const showError = useCallback(
    (msg: string) => {
      pushNotice(msg, 'err');
    },
    [pushNotice]
  );

  // A sudo prompt belongs to the turn that asked for it; when that turn ends
  // (interrupted/failed) the backend oneshot receiver is gone, so answer the
  // queued prompts with `null` to drop them instead of leaving senders stranded.
  const clearPendingSudosForSession = useCallback((sid: string) => {
    const mine = pendingSudosRef.current.filter((p) => p.session_id === sid);
    if (mine.length === 0) return;
    setPendingSudos((prev) => prev.filter((p) => p.session_id !== sid));
    mine.forEach((p) => {
      void api.resolveSudo(p.session_id, null, p.request_id).catch(() => {});
    });
  }, []);

  useEffect(() => {
    document.documentElement.setAttribute('data-theme', effectiveThemeMode);
    document.documentElement.setAttribute('data-variant', themeVariant);
    document.documentElement.setAttribute('data-content-width', contentWidth);
    document.documentElement.style.setProperty('--sidebar-width', `${sidebarWidth}px`);
    document.documentElement.style.setProperty('--wave-color', waveSettings.color);
    document.documentElement.style.setProperty('--wave-strength', String(waveSettings.strength));
    document.documentElement.style.setProperty('--wave-duration', `${waveSettings.duration}s`);
    document.documentElement.style.setProperty('--wave-angle', `${waveSettings.angle}deg`);
    document.documentElement.style.setProperty('--wave-direction', waveSettings.direction);
    document.documentElement.style.setProperty('--wave-size', `${waveSettings.size}%`);
  }, [effectiveThemeMode, themeVariant, contentWidth, sidebarWidth, waveSettings]);

  useEffect(() => {
    try {
      localStorage.setItem('luna.wave.v1', JSON.stringify(waveSettings));
    } catch {
      // ignore quota
    }
  }, [waveSettings]);

  // Global keyboard shortcuts (TUI parity: Ctrl+K/P Palette, Ctrl+B Sidebar,
  // Ctrl+Shift+W Width, Ctrl+Shift+Z Zen, Ctrl+F Find, Ctrl+/ Shortcuts).
  useEffect(() => {
    const onGlobalKey = (e: KeyboardEvent) => {
      const mod = e.ctrlKey || e.metaKey;
      if (mod && (e.key.toLowerCase() === 'k' || e.key.toLowerCase() === 'p') && !e.shiftKey) {
        e.preventDefault();
        setPaletteOpen((v) => !v);
      } else if (mod && e.key.toLowerCase() === 'b' && !e.shiftKey) {
        e.preventDefault();
        setSidebarOpen((v) => !v);
      } else if (mod && e.shiftKey && e.key.toLowerCase() === 'w') {
        e.preventDefault();
        cycleContentWidth();
      } else if (mod && e.shiftKey && e.key.toLowerCase() === 'z') {
        e.preventDefault();
        setZenMode((v) => !v);
      } else if (mod && e.key === '/') {
        e.preventDefault();
        setShortcutsOpen((v) => !v);
      } else if (mod && e.key.toLowerCase() === 'f' && !e.shiftKey && currentTab === 'chat') {
        e.preventDefault();
        setFindOpen(true);
      }
    };
    window.addEventListener('keydown', onGlobalKey);
    return () => window.removeEventListener('keydown', onGlobalKey);
  }, [cycleContentWidth, currentTab]);

  // Sidebar drag-resize listeners. Ignored while the docked sidebar is in
  // overlay mode (<=768px there is nothing docked to resize) and clamped
  // so the main pane always keeps >=280px.
  useEffect(() => {
    if (!draggingSidebar) return;
    const onMove = (e: MouseEvent) => {
      if (isNarrowViewport) return;
      const maxW = Math.max(200, Math.min(440, window.innerWidth - 280));
      const next = Math.max(200, Math.min(maxW, e.clientX));
      setSidebarWidth(next);
    };
    const onUp = () => {
      setDraggingSidebar(false);
      try {
        localStorage.setItem('luna.sidebarWidth.v1', String(sidebarWidth));
      } catch {
        // ignore quota
      }
    };
    window.addEventListener('mousemove', onMove);
    window.addEventListener('mouseup', onUp);
    return () => {
      window.removeEventListener('mousemove', onMove);
      window.removeEventListener('mouseup', onUp);
    };
  }, [draggingSidebar, sidebarWidth, isNarrowViewport]);

  const flushBufferedDeltas = useCallback(() => {
    if (rafIdRef.current !== null) {
      cancelAnimationFrame(rafIdRef.current);
      rafIdRef.current = null;
    }
    const contentChunk = pendingContentDeltaRef.current;
    const reasoningChunk = pendingReasoningDeltaRef.current;
    pendingContentDeltaRef.current = '';
    pendingReasoningDeltaRef.current = '';

    if (!contentChunk && !reasoningChunk) return;

    setMessages((prev) => {
      const last = prev[prev.length - 1];
      if (last && last.role === 'assistant') {
        return [
          ...prev.slice(0, -1),
          {
            ...last,
            content: contentChunk ? (last.content || '') + contentChunk : last.content,
            reasoning: reasoningChunk ? (last.reasoning || '') + reasoningChunk : last.reasoning,
          },
        ];
      }
      return [
        ...prev,
        {
          role: 'assistant',
          content: contentChunk || '',
          reasoning: reasoningChunk || undefined,
          tool_calls: [],
        },
      ];
    });
  }, []);

  const scheduleDeltaFlush = useCallback(() => {
    if (rafIdRef.current !== null) return;
    rafIdRef.current = requestAnimationFrame(() => {
      rafIdRef.current = null;
      flushBufferedDeltas();
    });
  }, [flushBufferedDeltas]);

  const refreshSessionState = useCallback(async (sid: string) => {
    const seq = ++sessionStateSeqRef.current;
    try {
      const st = await api.getSessionState(sid);
      if (activeSessionIdRef.current !== sid || seq !== sessionStateSeqRef.current) return;
      const incomingMode = st.working_mode ?? st.mode;
      // Announce remote mode changes (another client / daemon-side switch):
      // only when it actually differs from what we already showed, and
      // never on the first load (prev ref starts null).
      if (incomingMode && prevSessionModeRef.current && incomingMode !== prevSessionModeRef.current) {
        pushNotice(
          `Mode: ${incomingMode === 'default' ? 'Default (one turn at a time)' : incomingMode === 'work' ? 'Work (24/7 autonomous loop)' : 'Plan (read-only)'}`
        );
      }
      if (incomingMode) prevSessionModeRef.current = incomingMode;
      setSessionMode(incomingMode);
      if (typeof st.approvals_enabled === 'boolean') setApprovalsEnabled(st.approvals_enabled);
      setReasoningEffort(st.reasoning_effort);
      setContextTokens(st.context_tokens);
      setContextWindow(st.context_window);
      setQueuedCount(st.queued_messages ? st.queued_messages.length : 0);
      setGoal(st.goal || null);
      setMemoryProjectFilter(st.memory_project_filter || null);
      setTurnRunning(st.turn_running);
    } catch {
      // session may not be materialized yet
    }
  }, []);

  const refreshProviders = useCallback(async () => {
    try {
      const list = await api.getProviders(activeSessionIdRef.current);
      setProviders(list);
    } catch {
      // ignore
    }
  }, []);

  const loadTranscript = useCallback(
    async (sid: string) => {
      setTranscriptLoading(true);
      try {
        const hist = await api.getTranscript(sid, 150);
        if (activeSessionIdRef.current === sid) {
          setMessages(hist);
          setHasEarlierTranscript(hist.length >= 150);
          // Transcript now holds the real rows: settle any pending bubbles
          // whose text already appears, so they never render twice.
          const histText = hist
            .map((m) => (typeof m.content === 'string' ? m.content : ''))
            .join('\n');
          setPendingMessages((prev) =>
            prev.filter((p) => p.sid !== sid || !p.text.trim() || !histText.includes(p.text.trim().slice(0, 60))),
          );
        }
        refreshSessionState(sid);
      } catch (e) {
        console.error('Failed to load transcript', e);
      } finally {
        if (activeSessionIdRef.current === sid) {
          setTranscriptLoading(false);
        }
      }
    },
    [refreshSessionState]
  );

  /** Fetch the previous page (`seq <` oldest loaded) and prepend it. ChatView
   *  keeps scroll position anchored after the prepend; the ref guard makes
   *  double-clicks and scroll-triggered repeats harmless. */
  const loadEarlierTranscript = useCallback(async () => {
    const sid = activeSessionIdRef.current;
    if (!sid || loadingEarlierRef.current) return;
    const oldestSeq = messagesRef.current.find((m) => typeof m.seq === 'number')?.seq;
    if (oldestSeq === undefined) return;
    loadingEarlierRef.current = true;
    setLoadingEarlier(true);
    try {
      const page = await api.getTranscript(sid, 150, oldestSeq);
      if (activeSessionIdRef.current !== sid) return;
      if (page.length === 0) {
        setHasEarlierTranscript(false);
        return;
      }
      setHasEarlierTranscript(page.length >= 150);
      setMessages((prev) => {
        const known = new Set(prev.map((m) => m.seq).filter((s): s is number => typeof s === 'number'));
        const fresh = page.filter((m) => m.seq === undefined || !known.has(m.seq));
        return fresh.length ? [...fresh, ...prev] : prev;
      });
    } catch (e) {
      console.error('Failed to load earlier transcript', e);
    } finally {
      loadingEarlierRef.current = false;
      setLoadingEarlier(false);
    }
  }, []);

  const loadArtifacts = useCallback(async (sid: string) => {
    try {
      const list = await api.listArtifacts(sid);
      if (activeSessionIdRef.current === sid) {
        setArtifacts(list);
      }
    } catch {
      // Artifacts are a view over the transcript; a failed load must not break chat.
    }
  }, []);

  // Refetch the session's artifact list whenever the active session changes.
  useEffect(() => {
    setArtifacts([]);
    if (activeSessionId) {
      loadArtifacts(activeSessionId);
    }
  }, [activeSessionId, loadArtifacts]);

  useEffect(() => {
    api
      .bootstrap()
      .then((data) => {
        setWorkspaceRoot(data.workspace_root || '');
        setLaunchWorkspaceRoot(data.launch_workspace_root || data.workspace_root || '');
        setSessions(data.sessions);
        setSidebarAgents(data.sidebar_agents || []);
        setProviders(data.providers || []);
        setDefaultProvider(data.default_provider || 'opencode');
        setDefaultModel(data.default_model || '');
        setCompactProvider(data.compact_provider || null);
        setCompactModel(data.compact_model || null);
        setBackgroundProvider(data.background_provider || null);
        setBackgroundModel(data.background_model || null);
        setApprovalProvider(data.approval_provider || null);
        setApprovalModel(data.approval_model || null);
        setInstructionsActive(data.instructions_active ?? 0);
        setTheme(data.theme || 'dark');
        if (data.display) setDisplaySettings(data.display);
        if (data.auto_compact) setAutoCompact(data.auto_compact);
        if (data.features) setFeatures(data.features);
        if (data.workers) setWorkers(data.workers);
        if (data.skills) setSkills(data.skills);
        if (data.mcp_servers) setMcpServers(data.mcp_servers);
        if (data.pinned_skills) setGlobalPinnedSkills(data.pinned_skills);

        if (data.sessions.length > 0) {
          let targetId = data.sessions[0].record.id;
          try {
            const saved = sessionStorage.getItem('luna.activeSessionId.v1');
            if (saved && data.sessions.some((s) => s.record.id === saved)) {
              targetId = saved;
            }
          } catch {
            // ignore storage errors
          }
          setActiveSessionId(targetId);
          loadTranscript(targetId);
        }
      })
      .catch((e) => showError(`Failed to initialize: ${String(e)}`));

    api.listSchedules().then(setSchedules).catch(() => {});
    api.listPlugins().then(setPlugins).catch(() => {});
    // Auto check on open: offer the popup in place of a spawned chip.
    api.checkUpdate().then((res) => {
      if (res.has_update) {
        setUpdateInfo(res);
        setIsUpdateModalOpen(true);
      }
    }).catch(() => {});
  }, [loadTranscript, showError]);

  // Track socket health for the banner, and resync the visible session after a
  // reconnect: events broadcast while the socket was down are simply missed.
  useEffect(() => {
    const unsubConnection = api.subscribeConnection(setWsConnected);
    const unsubReconnect = api.subscribeReconnect(() => {
      api.listSessions(150).then(setSessions).catch(() => {});
      const sid = activeSessionIdRef.current;
      if (sid) {
        loadTranscript(sid);
      }
    });
    return () => {
      unsubConnection();
      unsubReconnect();
    };
  }, [loadTranscript]);

  useEffect(() => {
    const unsub = api.subscribeEvents((event) => {
      const currSid = activeSessionIdRef.current;

      switch (event.kind) {
        case 'resync': {
          // The server's broadcast overflowed and dropped events for this socket;
          // reload the visible transcript rather than staying silently out of sync.
          const sid = activeSessionIdRef.current;
          if (sid) {
            loadTranscript(sid);
          }
          break;
        }
        case 'turn_started':
          if (event.session_id === currSid) {
            setTurnRunning(true);
            liveToolCallsRef.current = [];
            // A queued message just became this turn's prompt: settle its
            // pending bubble (the real user row renders from here on).
            setPendingMessages((prev) => prev.filter((p) => !(p.sid === event.session_id && p.mode === 'queue')));
            const opt = optimisticQueryRef.current;
            if (opt && opt.sid === event.session_id && opt.query === event.query) {
              optimisticQueryRef.current = null;
            } else {
              setMessages((prev) => [
                ...prev,
                { role: 'user', content: event.query, tool_calls: [] },
              ]);
            }
          }
          break;

        case 'content_delta':
          if (event.session_id === currSid) {
            pendingContentDeltaRef.current += event.delta;
            scheduleDeltaFlush();
          }
          break;

        case 'reasoning_delta':
          if (event.session_id === currSid) {
            pendingReasoningDeltaRef.current += event.delta;
            scheduleDeltaFlush();
          }
          break;

        case 'tool_executing':
          if (event.session_id === currSid) {
            flushBufferedDeltas();
            liveToolSeqRef.current += 1;
            const callId = `live-${liveToolSeqRef.current}`;
            liveToolCallsRef.current.push({ id: callId, name: event.name });
            setMessages((prev) => {
              const last = prev[prev.length - 1];
              const tc = {
                id: callId,
                name: event.name,
                arguments: event.arguments,
              };
              if (last && last.role === 'assistant') {
                return [
                  ...prev.slice(0, -1),
                  { ...last, tool_calls: [...last.tool_calls, tc] },
                ];
              }
              return [...prev, { role: 'assistant', content: '', tool_calls: [tc] }];
            });
          }
          break;

        case 'tool_executed':
          if (event.session_id === currSid) {
            flushBufferedDeltas();
            const matchIdx = liveToolCallsRef.current.findIndex((t) => t.name === event.name);
            let callId: string | undefined;
            if (matchIdx >= 0) {
              callId = liveToolCallsRef.current[matchIdx].id;
              liveToolCallsRef.current.splice(matchIdx, 1);
            }
            setMessages((prev) => [
              ...prev,
              {
                role: 'tool',
                content: event.output,
                tool_call_id: callId,
                is_error: event.is_error,
                tool_calls: [],
              },
            ]);
            if (
              event.name === 'plugin_create' ||
              event.name === 'plugin_reload' ||
              event.name === 'plugin_remove'
            ) {
              api.listPlugins().then(setPlugins).catch(() => {});
              api
                .bootstrap(event.session_id)
                .then((boot) => setSidebarAgents(boot.sidebar_agents || []))
                .catch(() => {});
              if (event.name === 'plugin_create' || event.name === 'plugin_reload') {
                try {
                  const created = JSON.parse(event.output) as PluginSummary;
                  if (
                    created &&
                    created.id &&
                    (created.has_custom_ui || (created.panels && created.panels.length > 0))
                  ) {
                    setActiveChatPluginId(created.id);
                    setPluginPanelOpen(true);
                  }
                } catch {
                  // ignore non-JSON outputs
                }
              }
            } else {
              // Refresh plugins if any registered plugin tool ran so live panels & custom UI update immediately.
              setPlugins((curr) => {
                if (curr.some((p) => p.tools?.includes(event.name))) {
                  api.listPlugins().then(setPlugins).catch(() => {});
                }
                return curr;
              });
            }
          }
          break;

        case 'approval_requested':
          if (event.session_id === currSid) {
            setPendingApproval({ ...event.request, request_id: event.request_id });
            // The decider could not answer (timeout/error): the user is the fallback judge, so
            // say so on the device even when this tab is in the background.
            const reason = event.request?.fallback_reason;
            if (reason) {
              notifyDevice('Luna needs your approval', reason);
            }
          }
          break;

        case 'clarify_requested':
          if (event.session_id === currSid) {
            setPendingClarify({ ...event.request, request_id: event.request_id });
          }
          break;

        case 'sudo_requested':
          // Queued regardless of the visible session: the prompt carries its origin
          // session, and leaving the asking session stranded is how a sudo command
          // used to hang. The modal answers the head of the queue.
          setPendingSudos((prev) =>
            prev.some((p) => p.request_id === event.request_id)
              ? prev
              : [
                  ...prev,
                  {
                    request_id: event.request_id,
                    session_id: event.session_id,
                    command: event.command,
                  },
                ]
          );
          break;

        case 'model_changed':
          if (event.session_id === currSid) {
            setDefaultProvider(event.provider);
            setDefaultModel(event.model);
            refreshSessionState(event.session_id);
          }
          break;

        case 'context_tokens_updated':
          if (event.session_id === currSid) {
            setContextTokens((prev) =>
              event.reset ? event.tokens_used : Math.max(prev, event.tokens_used)
            );
          }
          break;

        case 'compaction_started':
          if (event.session_id === currSid) {
            pushNotice(event.forced ? 'Compacting conversation…' : 'Auto-compacting context…');
          }
          break;

        case 'compaction_finished':
          if (event.session_id === currSid) {
            if (event.error) {
              pushNotice(`Compaction skipped: ${event.error}`, 'err');
            } else if (event.turns) {
              pushNotice(`Compacted ${event.turns} turns (${event.messages || 0} messages).`);
              loadTranscript(event.session_id);
            }
          }
          break;

        case 'memory_saved':
          if (event.session_id === currSid) {
            pushNotice(`Saved memory: ${event.name}`);
          }
          break;

        case 'note_saved':
          if (event.session_id === currSid) {
            pushNotice(`Saved note: ${event.name}`);
          }
          break;

        case 'subagent_started':
          if (event.session_id === currSid) {
            pushNotice(`Subagent started: ${event.goal.slice(0, 60)}`);
          }
          break;

        case 'subagent_progress':
          if (event.session_id === currSid) {
            setSubagentProgress((prev) => ({
              ...prev,
              [event.id]: { activity: event.activity, ts: Date.now() },
            }));
          }
          break;

        case 'subagent_finished':
          if (event.session_id === currSid) {
            setSubagentProgress((prev) => {
              const next = { ...prev };
              delete next[event.id];
              return next;
            });
            // Dedupe: the slim background-event row already shows this in the
            // transcript. Toast only when viewing this session and the parent
            // is idle, so a busy/off-session finish never double-notifies.
            if (!turnRunningRef.current) {
              pushNotice(
                `Subagent ${event.success ? 'finished' : 'failed'}: ${event.summary.slice(0, 80)}`,
                event.success ? 'info' : 'err'
              );
            }
          }
          break;

        case 'job_completed':
          if (event.session_id === currSid) {
            pushNotice(`Job "${event.command}" ${event.status} (${event.elapsed_secs}s)`);
          }
          break;

        case 'steered':
          if (event.session_id === currSid) {
            // The agent picked the steer up: settle matching pending bubbles
            // (by text prefix, since events carry no id). Keep the toast
            // short-lived confirmation only; the bubble is the record.
            setPendingMessages((prev) =>
              prev.filter(
                (p) =>
                  !(
                    p.sid === event.session_id &&
                    p.text.trim() &&
                    (p.text.trim().startsWith(event.text.trim().slice(0, 40)) ||
                      event.text.trim().startsWith(p.text.trim().slice(0, 40)))
                  ),
              ),
            );
            pushNotice(`Steered turn: "${event.text.slice(0, 60)}"`);
          }
          break;

        case 'interrupted':
          clearPendingSudosForSession(event.session_id);
          if (event.session_id === currSid) {
            flushBufferedDeltas();
            setTurnRunning(false);
            setPendingApproval(null);
            setPendingClarify(null);
            refreshSessionState(event.session_id);
          }
          break;

        case 'artifact_recorded':
          if (event.session_id === currSid) {
            const incoming = event.artifact;
            if (incoming && typeof incoming === 'object' && 'id' in incoming) {
              setArtifacts((prev) =>
                prev.some((a) => a.id === incoming.id) ? prev : [...prev, incoming]
              );
            }
          }
          break;

        case 'turn_finished':
          clearPendingSudosForSession(event.session_id);
          if (event.session_id === currSid) {
            flushBufferedDeltas();
            setTurnRunning(false);
            setPendingApproval(null);
            setPendingClarify(null);
            loadTranscript(event.session_id);
            loadArtifacts(event.session_id);
          }
          api.listSessions(150).then(setSessions).catch(() => {});
          break;

        case 'turn_failed':
          clearPendingSudosForSession(event.session_id);
          if (event.session_id === currSid) {
            flushBufferedDeltas();
            setTurnRunning(false);
            setPendingApproval(null);
            setPendingClarify(null);
            refreshSessionState(event.session_id);
            setMessages((prev) => [
              ...prev,
              {
                role: 'assistant',
                content: `**Error:** ${event.error}`,
                tool_calls: [],
              },
            ]);
          }
          break;
      }
    });

    return () => {
      unsub();
      if (rafIdRef.current !== null) {
        cancelAnimationFrame(rafIdRef.current);
      }
    };
  }, [
    flushBufferedDeltas,
    loadTranscript,
    loadArtifacts,
    scheduleDeltaFlush,
    refreshSessionState,
    pushNotice,
    clearPendingSudosForSession,
  ]);

  const handleSelectSession = useCallback(
    (sid: string) => {
      const prevSid = activeSessionIdRef.current;
      if (
        prevSid &&
        prevSid !== sid &&
        messagesRef.current.length === 0 &&
        !turnRunningRef.current
      ) {
        api
          .deleteSession(prevSid)
          .then(() => {
            setSessions((prev) => prev.filter((s) => s.record.id !== prevSid));
          })
          .catch(() => {});
      }
      pendingContentDeltaRef.current = '';
      pendingReasoningDeltaRef.current = '';
      liveToolCallsRef.current = [];
      setActiveSessionId(sid);
      setActiveChatPluginId(null);
      setPendingApproval(null);
      setPendingClarify(null);
      setMessages([]);
      setSubagentProgress({});
      setPendingMessages((prev) => prev.filter((p) => p.sid === sid));
      setTranscriptLoading(true);
      setTurnRunning(false);
      loadTranscript(sid);
      if (window.matchMedia?.(NARROW_QUERY).matches ?? window.innerWidth <= 768) {
        setSidebarOpen(false);
      }
    },
    [loadTranscript]
  );

  const handleNewSession = useCallback(
    async (agentId?: string | null) => {
      const prevSid = activeSessionIdRef.current;
      if (
        prevSid &&
        messagesRef.current.length === 0 &&
        !turnRunningRef.current
      ) {
        if (!agentId) {
          handleSelectSession(prevSid);
          setCurrentTab('chat');
          return;
        }
        api.deleteSession(prevSid).catch(() => {});
      }
      try {
        const sid = await api.createSession(agentId);
        const updated = await api.listSessions(150);
        setSessions(updated);
        handleSelectSession(sid);
        if (agentId) {
          setActiveChatPluginId(agentId);
          setPluginPanelOpen(true);
        }
        setCurrentTab('chat');
      } catch (e) {
        showError(`Failed to create session: ${String(e)}`);
      }
    },
    [handleSelectSession, showError]
  );

  const handleForkSession = useCallback(
    async (sid: string) => {
      try {
        const newSid = await api.forkSession(sid);
        const updated = await api.listSessions(150);
        setSessions(updated);
        handleSelectSession(newSid);
        pushNotice('Conversation forked.');
      } catch (e) {
        showError(`Failed to fork session: ${String(e)}`);
      }
    },
    [handleSelectSession, showError, pushNotice]
  );

  const handleDeleteSession = useCallback(
    async (sid: string) => {
      try {
        await api.deleteSession(sid);
        const updated = await api.listSessions(150);
        setSessions(updated);
        if (activeSessionIdRef.current === sid) {
          if (updated.length > 0) {
            handleSelectSession(updated[0].record.id);
          } else {
            setActiveSessionId(null);
            setMessages([]);
            setSubagentProgress({});
            setTranscriptLoading(false);
          }
        }
      } catch (e) {
        showError(`Failed to delete session: ${String(e)}`);
      }
    },
    [handleSelectSession, showError]
  );

  const handleRenameSession = useCallback(
    async (sid: string, name: string) => {
      try {
        await api.renameSession(sid, name);
        const updated = await api.listSessions(150);
        setSessions(updated);
      } catch (e) {
        showError(`Failed to rename session: ${String(e)}`);
      }
    },
    [showError]
  );

  const handleSendMessage = useCallback(
    async (text: string, images?: string[], sendMode?: 'steer' | 'queue' | 'continue') => {
      const sid = activeSessionIdRef.current;
      if (!sid) return;

      const composedDisplay =
        images && images.length > 0
          ? `${text}${text ? '\n\n' : ''}${images.join('\n\n')}`
          : text;

      if (!turnRunning) {
        // `/continue` sends no new prompt: the visible row is the command
        // itself, not an empty user message.
        const display = sendMode === 'continue' ? '/continue' : composedDisplay;
        optimisticQueryRef.current = { sid, query: display };
        setTurnRunning(true);
        setMessages((prev) => [
          ...prev,
          { role: 'user', content: display, tool_calls: [] },
        ]);
      } else if (sendMode === 'continue') {
        // A wake while a turn runs: show that continue was requested; the
        // daemon answers with a conflict in that case.
        setMessages((prev) => [
          ...prev,
          { role: 'user', content: '/continue', tool_calls: [] },
        ]);
      } else {
        // Mid-turn send (steer / queue / plain Enter redirect): show the
        // message IMMEDIATELY as a pending bubble so it never looks lost
        // while the agent is still working. Settled on `steered` /
        // `turn_started` / transcript reload; rolled back on send failure.
        const pendingId = `pm-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
        const pendingMode: 'steer' | 'queue' | 'redirect' =
          sendMode === 'queue' ? 'queue' : sendMode === 'steer' ? 'steer' : 'redirect';
        setPendingMessages((prev) => [
          ...prev,
          { id: pendingId, sid, text, mode: pendingMode, images },
        ]);
        // Follow the tail so the new bubble is seen even if scrolled up.
        requestAnimationFrame(() => {
          const el = document.querySelector('.messages-area');
          if (el) el.scrollTo({ top: el.scrollHeight, behavior: 'smooth' });
        });
      }

      try {
        await api.sendMessage(sid, text, { images, mode: sendMode });
        if (turnRunning && sendMode === 'queue') {
          setQueuedCount((c) => c + 1);
          // The pending bubble is the record; no toast needed.
        }
      } catch (e) {
        optimisticQueryRef.current = null;
        if (!turnRunning) setTurnRunning(false);
        // Roll back the optimistic pending bubble for this send.
        if (turnRunning) {
          setPendingMessages((prev) => prev.filter((p) => p.sid !== sid || p.text !== text));
        }
        // `auto` gate: hold the text, open the setup popup, and auto-send once
        // the decision model and an active instruction are both in place.
        if (e instanceof DecisionModelNotConfiguredError) {
          setDecisionGate({
            text,
            images,
            sendMode,
            needsModel: e.needs.decision_model,
            needsInstructions: e.needs.instructions,
            draft: composedDisplay,
          });
          void api
            .listInstructions()
            .then((items) => setInstructionsActive(items.filter((i) => i.active).length))
            .catch(() => {});
          return;
        }
        showError(`Failed to send message: ${String(e)}`);
      }
    },
    [showError, turnRunning, pushNotice]
  );

  // Ref so the flush callback below stays stable while still calling the latest sender.
  const handleSendMessageRef = useRef(handleSendMessage);
  handleSendMessageRef.current = handleSendMessage;

  // Auto-send the held message once `auto` has both halves: the decision model and at least
  // one active priority instruction. Called after a model pick and after an instruction save.
  const flushHeldDecisionMessage = useCallback(() => {
    const gate = decisionGateRef.current;
    if (!gate) return;
    const modelReady = !gate.needsModel || !!approvalModelRef.current;
    const instructionsReady = !gate.needsInstructions || instructionsActiveRef.current > 0;
    if (!modelReady || !instructionsReady) {
      return;
    }
    setDecisionGate(null);
    pushNotice('Decision model configured — sending your message.', 'info');
    void handleSendMessageRef.current(gate.text, gate.images, gate.sendMode);
  }, [approvalModel, instructionsActive, pushNotice]);

  const handleChangeMode = useCallback(
    async (mode: AgentMode) => {
      const sid = activeSessionIdRef.current;
      if (!sid) return;
      setSessionMode(mode);
      try {
        await api.setSessionMode(sid, mode);
        pushNotice(
          `Mode: ${mode === 'default' ? 'Default (one turn at a time)' : mode === 'work' ? 'Work (24/7 autonomous loop)' : 'Plan (read-only)'} — approvals unchanged (${approvalsEnabled ? 'on' : 'off'})`
        );
      } catch (e) {
        showError(`Failed to change mode: ${String(e)}`);
      }
    },
    [showError, pushNotice]
  );

  const handleSetApprovals = useCallback(
    async (enabled: boolean) => {
      const sid = activeSessionIdRef.current;
      if (!sid) return;
      setApprovalsEnabled(enabled);
      try {
        const res = await api.setSessionApprovals(sid, enabled);
        setApprovalsEnabled(res.approvals_enabled);
        if (res.working_mode) setSessionMode(res.working_mode);
        // Silent on success: the approvals toggle already shows the new state.
      } catch (e) {
        showError(`Failed to change approvals: ${String(e)}`);
      }
    },
    [showError]
  );

  const handleChangeReasoning = useCallback(
    async (effort: string | null) => {
      const sid = activeSessionIdRef.current;
      if (!sid) return;
      setReasoningEffort(effort);
      try {
        await api.setSessionReasoning(sid, effort);
        pushNotice(`Thinking effort: ${effort || 'off'}`);
      } catch (e) {
        showError(`Failed to set reasoning effort: ${String(e)}`);
      }
    },
    [showError, pushNotice]
  );

  const handleCompactSession = useCallback(async () => {
    const sid = activeSessionIdRef.current;
    if (!sid) return;
    try {
      // The daemon folds in the background and answers immediately; the
      // compaction_started/compaction_finished events announce the outcome.
      await api.compactSession(sid);
    } catch (e) {
      showError(String(e));
    }
  }, [showError]);

  const handleSummarizeSession = useCallback(async () => {
    const sid = activeSessionIdRef.current;
    if (!sid) return;
    try {
      const res = await api.summarizeSession(sid);
      const updated = await api.listSessions(150);
      setSessions(updated);
      handleSelectSession(res.session_id);
      pushNotice('Summarized and started a fresh session.');
    } catch (e) {
      showError(String(e));
    }
  }, [handleSelectSession, pushNotice, showError]);

  const handleRememberSession = useCallback(async () => {
    const sid = activeSessionIdRef.current;
    if (!sid) return;
    try {
      const res = await api.rememberSession(sid);
      pushNotice(`Memory pass saved ${res.memories} memories, ${res.notes} notes.`);
    } catch (e) {
      showError(String(e));
    }
  }, [pushNotice, showError]);

  const handleTriggerUpdate = useCallback(async () => {
    setIsUpdating(true);
    pushNotice('Downloading and installing update...', 'info');
    try {
      const res = await api.applyUpdate();
      if (res.success) {
        pushNotice(res.message, 'info');
        setUpdateInfo(null);
      } else {
        showError(res.message);
      }
    } catch (e) {
      showError(`Update failed: ${String(e)}`);
    } finally {
      setIsUpdating(false);
      setIsUpdateModalOpen(false);
    }
  }, [pushNotice, showError]);

  // "Update later": close for this open, keep `updateInfo` so the Settings
  // button stays morphed to Download. Reopening the app re-offers it.
  const handleUpdateLater = useCallback(() => {
    setIsUpdateModalOpen(false);
  }, []);

  // Settings row: when nothing is held, force a fresh check; when a newer
  // release is held, (re)open its popup.
  const handleCheckForUpdates = useCallback(async () => {
    if (updateInfo?.has_update) {
      setIsUpdateModalOpen(true);
      return;
    }
    pushNotice('Checking for updates…', 'info');
    try {
      const res = await api.checkUpdate();
      if (res.has_update) {
        setUpdateInfo(res);
        setIsUpdateModalOpen(true);
      } else {
        pushNotice(`Luna is up to date (${res.current_version}).`, 'info');
      }
    } catch (e) {
      showError(`Update check failed: ${String(e)}`);
    }
  }, [updateInfo, pushNotice, showError]);

  const handleSlashCommand = useCallback(
    (raw: string, images?: string[]): boolean => {
      const trimmed = raw.trim();
      if (!trimmed.startsWith('/')) return false;
      const spaceIdx = trimmed.indexOf(' ');
      const cmd = (spaceIdx === -1 ? trimmed : trimmed.slice(0, spaceIdx)).toLowerCase();
      const arg = spaceIdx === -1 ? '' : trimmed.slice(spaceIdx + 1).trim();
      const sid = activeSessionIdRef.current;

      if (cmd === '/model') {
        const btn = document.querySelector('.composer-model-pill');
        setModelPickerAnchor(btn ? btn.getBoundingClientRect() : null);
        setModelPickerTarget('session');
        setIsModelPickerOpen(true);
        return true;
      }
      if (cmd === '/thinking' || cmd === '/reasoning') {
        if (!arg) {
          setActiveDrawer(null);
          pushNotice(`Current thinking effort: ${reasoningEffort || 'off'}`);
        } else {
          handleChangeReasoning(arg === 'off' || arg === 'none' ? null : arg);
        }
        return true;
      }
      if (cmd === '/plan') {
        handleChangeMode(sessionMode === 'plan' ? 'default' : 'plan');
        return true;
      }
      if (cmd === '/mode') {
        if (arg === 'default' || arg === 'work' || arg === 'plan') {
          handleChangeMode(arg);
        } else {
          handleChangeMode(
            sessionMode === 'default' ? 'work' : sessionMode === 'work' ? 'plan' : 'default'
          );
        }
        return true;
      }
      if (cmd === '/work') {
        handleChangeMode('work');
        return true;
      }
      if (cmd === '/approvals' || cmd === '/yolo') {
        const next =
          arg === 'off' || arg === 'disable'
            ? false
            : arg === 'on' || arg === 'enable'
              ? true
              : !approvalsEnabled;
        void handleSetApprovals(next);
        return true;
      }
      if (cmd === '/compact') {
        handleCompactSession();
        return true;
      }
      if (cmd === '/auto-compact') {
        setSettingsTab('models');
        setIsSettingsOpen(true);
        return true;
      }
      if (cmd === '/summarize') {
        handleSummarizeSession();
        return true;
      }
      if (cmd === '/remember') {
        handleRememberSession();
        return true;
      }
      if (cmd === '/memory' || cmd === '/notes') {
        if (cmd === '/memory' && arg && sid) {
          const next = arg === 'reset' || arg === 'all' ? null : arg;
          api
            .setMemoryScope(sid, next)
            .then(() => {
              setMemoryProjectFilter(next);
              pushNotice(next ? `Memory scope: ${next}` : 'Memory scope cleared.');
            })
            .catch((e) => showError(String(e)));
        } else {
          setCurrentTab('memories');
        }
        return true;
      }
      if (cmd === '/todo') {
        pushNotice('Todos appear as cards in the conversation when the agent updates them.');
        return true;
      }
      if (cmd === '/diff') {
        openInspector('diff');
        return true;
      }
      if (cmd === '/rewind') {
        setActiveDrawer('checkpoints');
        return true;
      }
      if (cmd === '/theme' || cmd === '/appearance') {
        openInspector('theme');
        return true;
      }
      if (cmd === '/mcp') {
        openInspector('mcp');
        return true;
      }
      if (cmd === '/hooks') {
        openInspector('hooks');
        return true;
      }
      if (cmd === '/pair') {
        openInspector('pair');
        return true;
      }
      if (cmd === '/kg') {
        openInspector('kg');
        return true;
      }
      if (cmd === '/shortcuts' || cmd === '/help') {
        setShortcutsOpen(true);
        return true;
      }
      if (cmd === '/wide') {
        cycleContentWidth();
        return true;
      }
      if (cmd === '/zen') {
        setZenMode((v) => !v);
        return true;
      }
      if (cmd === '/subagents' || cmd === '/tasks') {
        setActiveDrawer('tasks');
        return true;
      }
      if (cmd === '/usage' || cmd === '/heartbeat') {
        setActiveDrawer('usage');
        return true;
      }
      if (cmd === '/update') {
        handleTriggerUpdate();
        return true;
      }
      if (cmd === '/goal') {
        if (!sid) return true;
        if (!arg) {
          setActiveDrawer('tasks');
        } else if (arg === 'stop' || arg === 'cancel') {
          api.manageGoal(sid, 'stop').then(() => {
            setGoal(null);
            pushNotice('Goal loop stop requested.');
          });
        } else {
          api
            .manageGoal(sid, 'start', arg, 10)
            .then((r) => {
              if (r.goal) setGoal(r.goal);
            })
            .catch((e) => showError(String(e)));
        }
        return true;
      }
      if (cmd === '/automation' || cmd === '/automations') {
        if (!arg) {
          setCurrentTab('chat');
          setComposerPrefill('/automation guide me with creating an  automation ');
          return true;
        }
        const prompt =
          `Automation Workflow Request:\n` +
          `1. First call \`skill_view\` with \`name: "automation"\` to load the global automation workflow instructions (covering dedicated profiles/mindsets, targeted working windows, trigger logic, continuous \`sleep\` loops, and scheduling).\n` +
          `2. Follow those instructions carefully for the user's request below.\n` +
          `3. If critical details (dedicated profile/mindset, targeted working time/timezone, cadence vs continuous sleep loop, trigger logic/stopping rules, tools/pipeline, or side-effect boundaries) are missing or ambiguous, call \`clarify\` first before creating profiles or schedules.\n` +
          `4. Once requirements are clear, create or tune any needed profiles (\`profile_create\` / \`profile_edit\`) and create or update the automation task(s) (\`schedule_create\` / \`schedule_edit\`).\n\n` +
          `User request:\n${arg}`;
        handleSendMessage(prompt, images);
        return true;
      }
      if (cmd === '/plugin' || cmd === '/plugins') {
        if (!arg) {
          setCurrentTab('chat');
          setComposerPrefill('/plugin help me create a ');
          return true;
        }
        const prompt =
          `Plugin Creation Request:\n` +
          `1. First call \`skill_view\` with \`name: "plugin"\` to load Luna's plugin architecture, \`@luna/sdk\` API reference, and QuickJS runtime rules.\n` +
          `2. Follow those instructions carefully for the user's request below.\n` +
          `3. If critical details (required tools/actions, external APIs or CLI tools, inputs/outputs, sidebar agent behavior, or global vs workspace scope) are missing or ambiguous, call \`clarify\` first before creating the plugin.\n` +
          `4. Once requirements are clear, implement, compile, and register the plugin using \`plugin_create\` (and verify \`"loaded": true\` with no errors).\n\n` +
          `User request:\n${arg}`;
        handleSendMessage(prompt, images);
        return true;
      }
      if (cmd === '/dir') {
        setIsWorkspacePickerOpen(true);
        return true;
      }
      if (cmd === '/connect') {
        setSettingsTab('accounts');
        setIsSettingsOpen(true);
        return true;
      }
      if (cmd === '/worker') {
        setSettingsTab('workers');
        setIsSettingsOpen(true);
        return true;
      }
      if (cmd === '/skills' && arg?.trim().toLowerCase().startsWith('pin')) {
        setIsSkillPinOpen(true);
        return true;
      }
      if (cmd === '/pin') {
        setIsSkillPinOpen(true);
        return true;
      }
      if (cmd === '/skills' || cmd === '/mcp') {
        setSettingsTab('features');
        setIsSettingsOpen(true);
        return true;
      }
      if (cmd === '/settings') {
        setSettingsTab('general');
        setIsSettingsOpen(true);
        return true;
      }
      if (cmd === '/continue') {
        if (arg) {
          showError('Usage: /continue — it takes no text.');
          return true;
        }
        if (!sid) return true;
        void handleSendMessage('', [], 'continue');
        return true;
      }
      if (cmd === '/new') {
        handleNewSession(null);
        return true;
      }
      if (cmd === '/fork' && sid) {
        handleForkSession(sid);
        return true;
      }
      if (cmd === '/delete' && sid) {
        handleDeleteSession(sid);
        return true;
      }
      if (cmd === '/name' && sid && arg) {
        handleRenameSession(sid, arg);
        return true;
      }

      // Check plugin-registered slash commands: /<cmd> [arg]
      const cmdName = cmd.slice(1);
      for (const p of plugins) {
        if (!p.enabled || !p.loaded) continue;
        if (p.commands?.some((c) => c.name === cmdName)) {
          api
            .runPluginCommand(p.id, cmdName, arg ? { input: arg, arg } : {})
            .then((res) => {
              if (res.summary) {
                setPlugins((prev) =>
                  prev.map((item) => (item.id === res.summary!.id ? res.summary! : item))
                );
              } else {
                api.listPlugins().then(setPlugins).catch(() => {});
              }
              pushNotice(res.output || `Ran /${cmdName}.`);
            })
            .catch((e) => showError(String(e)));
          return true;
        }
      }

      // Check configured workers: /<name> <task>
      const workerKey = cmd.slice(1);
      if (workers[workerKey] && sid && arg) {
        api
          .runWorker(sid, workerKey, arg, images)
          .then((r) => {
            pushNotice(`Worker /${r.worker} started (${r.model}).`);
            setActiveDrawer('tasks');
          })
          .catch((e) => showError(String(e)));
        return true;
      }

      // Installed skills dispatch as a normal turn in the TUI (`/<skill-name> <task>`),
      // so let those fall through to the model instead of calling them unknown.
      if (skills.some((s) => s.name.toLowerCase() === workerKey)) {
        return false;
      }

      // An unrecognized /command is almost always a typo (or a TUI-only command this
      // surface does not have). Say so instead of sending it to the model as chat.
      // Single-token command shapes only: paths and other slash-led text still go
      // through as messages, matching the TUI's looks_like_path exemption.
      if (/^\/[a-z][a-z0-9_-]*$/i.test(cmd)) {
        showError(`Unrecognized command '${cmd}'. Type / to see available commands.`);
        return true;
      }

      return false;
    },
    [
      reasoningEffort,
      sessionMode,
      plugins,
      workers,
      handleChangeReasoning,
      handleChangeMode,
      handleSetApprovals,
      approvalsEnabled,
      handleCompactSession,
      handleSummarizeSession,
      handleRememberSession,
      handleNewSession,
      handleForkSession,
      handleDeleteSession,
      handleRenameSession,
      handleSendMessage,
      pushNotice,
      showError,
      skills,
    ]
  );

  const handleInterrupt = useCallback(async () => {
    const sid = activeSessionIdRef.current;
    if (!sid) return;
    try {
      await api.interrupt(sid);
    } catch (e) {
      console.error(e);
    }
  }, []);

  const handleResolveApproval = useCallback(
    async (
      decision: 'run' | 'deny' | 'run_with_args' | 'deny_with_feedback',
      args?: unknown,
      feedback?: string
    ) => {
      const sid = activeSessionIdRef.current;
      if (!sid) return;
      const reqId = pendingApproval?.request_id;
      try {
        await api.resolveApproval(sid, decision, args, feedback, reqId);
        setPendingApproval(null);
      } catch (e) {
        showError(`Failed to resolve approval: ${String(e)}`);
      }
    },
    [pendingApproval, showError]
  );

  const handleResolveClarify = useCallback(
    async (answers: Array<string | string[]>) => {
      const sid = activeSessionIdRef.current;
      if (!sid) return;
      const reqId = pendingClarify?.request_id;
      try {
        await api.resolveClarify(sid, answers, reqId);
        setPendingClarify(null);
      } catch (e) {
        showError(`Failed to resolve clarification: ${String(e)}`);
      }
    },
    [pendingClarify, showError]
  );

  const handleResolveSudo = useCallback(
    async (password: string | null) => {
      const target = pendingSudosRef.current[0];
      if (!target) return;
      try {
        await api.resolveSudo(target.session_id, password, target.request_id);
        setPendingSudos((prev) => prev.filter((p) => p.request_id !== target.request_id));
      } catch (e) {
        showError(`Failed to submit sudo password: ${String(e)}`);
      }
    },
    [showError]
  );

  const handleSelectModel = useCallback(
    async (provider: string, model: string, scope: ModelScope, target: ModelTarget) => {
      const sid = activeSessionIdRef.current;
      if (target === 'compact') {
        setCompactProvider(provider);
        setCompactModel(model);
      } else if (target === 'bgsaver') {
        setBackgroundProvider(provider);
        setBackgroundModel(model);
      } else if (target === 'approval') {
        setApprovalProvider(provider);
        setApprovalModel(model);
      } else {
        setDefaultProvider(provider);
        setDefaultModel(model);
        if (sid) {
          setSessions((prev) =>
            prev.map((s) =>
              s.record.id === sid
                ? { ...s, record: { ...s.record, model: [provider, model] } }
                : s
            )
          );
        }
      }
      pushNotice(`Model set: ${provider} / ${model}`);
      await api.setDefaultModel(provider, model, sid, scope, target);
      if (sid) {
        void refreshSessionState(sid);
      }
      // A decision-model pick may have armed (or unarmed) the `auto` send gate: refresh the
      // count and send the held message once nothing is missing.
      if (target === 'approval') {
        api
          .listInstructions()
          .then((items) => setInstructionsActive(items.filter((i) => i.active).length))
          .catch(() => {});
        flushHeldDecisionMessage();
      }
    },
    [refreshSessionState, pushNotice, flushHeldDecisionMessage]
  );

  const handleRefreshProvider = useCallback(
    async (providerId: string, credentialId?: string, force = true): Promise<string[]> => {
      const models = await api.refreshProviderModels(providerId, credentialId, force);
      if (!credentialId) {
        setProviders((prev) =>
          prev.map((p) => (p.id === providerId ? { ...p, models } : p))
        );
      }
      return models;
    },
    []
  );

  const handleSaveCredential = useCallback(
    async (provider: string, key: string, label?: string) => {
      await api.saveCredential(provider, key, label, true);
      await refreshProviders();
    },
    [refreshProviders]
  );

  const handleRemoveCredential = useCallback(
    async (provider: string, credId: string) => {
      await api.removeCredential(provider, credId);
      await refreshProviders();
    },
    [refreshProviders]
  );

  const handleSetPriorityAccount = useCallback(
    async (provider: string, credId: string, scope: 'session' | 'global') => {
      await api.setPriorityCredential(
        provider,
        credId,
        scope,
        activeSessionIdRef.current
      );
      await refreshProviders();
      pushNotice(
        scope === 'session'
          ? `Session priority account updated for ${provider}.`
          : `Global priority account updated for ${provider}.`
      );
    },
    [refreshProviders, pushNotice]
  );

  const handleSetRotationStrategy = useCallback(
    async (provider: string, strategy: RotationStrategy) => {
      await api.setRotationStrategy(provider, strategy);
      await refreshProviders();
    },
    [refreshProviders]
  );

  const handleResetCooldowns = useCallback(
    async (provider?: string) => {
      await api.resetCooldowns(provider);
      await refreshProviders();
    },
    [refreshProviders]
  );

  const handleAddCustomProvider = useCallback(
    async (payload: {
      id: string;
      base_url: string;
      api_key?: string;
      context_window?: number;
    }) => {
      await api.addCustomProvider(payload);
      await refreshProviders();
    },
    [refreshProviders]
  );

  const handleRemoveCustomProvider = useCallback(
    async (providerId: string) => {
      await api.removeCustomProvider(providerId);
      await refreshProviders();
      pushNotice(`Removed custom provider "${providerId}".`);
    },
    [refreshProviders, pushNotice]
  );

  const handleSelectWorkspace = useCallback(
    async (path: string, scope: 'session' | 'global' = 'session', reset = false) => {
      const res = await api.setWorkspace(path, scope, reset);
      setWorkspaceRoot(res.workspace_root);
      pushNotice(`Workspace: ${res.workspace_root}`);
    },
    [pushNotice]
  );

  const handleUpdateSettings = useCallback(async (patch: Record<string, unknown>) => {
    await api.updateSettings(patch);
    if (patch.theme === 'dark' || patch.theme === 'light') {
      setTheme(patch.theme);
      setDisplaySettings((prev) => ({ ...prev, theme: patch.theme as 'dark' | 'light' }));
    }
    if (typeof patch.auto_collapse === 'boolean') {
      setDisplaySettings((prev) => ({ ...prev, auto_collapse: patch.auto_collapse as boolean }));
    }
    if (typeof patch.auto_hide_thinking === 'boolean') {
      setDisplaySettings((prev) => ({
        ...prev,
        auto_hide_thinking: patch.auto_hide_thinking as boolean,
      }));
    }
    if (typeof patch.auto_compact_enabled === 'boolean') {
      setAutoCompact((prev) => ({ ...prev, enabled: patch.auto_compact_enabled as boolean }));
    }
    if (typeof patch.auto_compact_threshold === 'number') {
      setAutoCompact((prev) => ({ ...prev, threshold: patch.auto_compact_threshold as number }));
    }
    if (typeof patch.auto_compact_percent === 'number') {
      setAutoCompact((prev) => ({ ...prev, percent: patch.auto_compact_percent as number }));
    }
    if (typeof patch.memory_enabled === 'boolean') {
      setFeatures((prev) => ({ ...prev, memory: patch.memory_enabled as boolean }));
    }
    if (typeof patch.notes_enabled === 'boolean') {
      setFeatures((prev) => ({ ...prev, notes: patch.notes_enabled as boolean }));
    }
    if (typeof patch.skills_enabled === 'boolean') {
      setFeatures((prev) => ({ ...prev, skills: patch.skills_enabled as boolean }));
    }
    if (typeof patch.mcp_enabled === 'boolean') {
      setFeatures((prev) => ({ ...prev, mcp: patch.mcp_enabled as boolean }));
    }
    if (patch.memory_mode === 'session' || patch.memory_mode === 'background') {
      setFeatures((prev) => ({
        ...prev,
        memory_mode: patch.memory_mode as 'session' | 'background',
      }));
    }
  }, []);

  const handleCreateSchedule = async (payload: {
    name: string;
    instruction: string;
    rule: string;
    target?: 'new_session_each_run' | 'single_new_session' | 'existing_session';
    session_id?: string;
    require_approval?: boolean;
    profile?: string;
    execution_mode?: 'scheduled' | 'continuous';
    active_window?: string;
    trigger_command?: string;
    trigger_logic?: string;
  }) => {
    try {
      await api.createSchedule(payload);
      const updated = await api.listSchedules();
      setSchedules(updated);
      pushNotice(`Created automation "${payload.name}".`);
    } catch (e) {
      showError(`Failed to create automation: ${String(e)}`);
    }
  };

  const handleUpdateSchedule = async (
    taskId: string,
    payload: {
      name?: string;
      instruction?: string;
      rule?: string;
      paused?: boolean;
      target?: 'new_session_each_run' | 'single_new_session' | 'existing_session';
      require_approval?: boolean;
      profile?: string;
      execution_mode?: 'scheduled' | 'continuous';
      active_window?: string;
      trigger_command?: string;
      trigger_logic?: string;
    }
  ) => {
    try {
      const updatedTask = await api.updateSchedule(taskId, payload);
      setSchedules((prev) =>
        prev.map((s) => (s.id === taskId ? updatedTask : s))
      );
      pushNotice(`Updated automation "${updatedTask.name}".`);
    } catch (e) {
      showError(`Failed to update automation: ${String(e)}`);
    }
  };

  const handleToggleSchedule = async (taskId: string, paused: boolean) => {
    try {
      const updatedTask = await api.toggleSchedule(taskId, paused);
      setSchedules((prev) =>
        prev.map((s) => (s.id === taskId ? updatedTask : s))
      );
    } catch (e) {
      showError(`Failed to toggle automation: ${String(e)}`);
    }
  };

  const handleRunSchedule = async (taskId: string): Promise<string | null> => {
    try {
      const res = await api.runSchedule(taskId);
      api.listSessions(150).then(setSessions).catch(() => {});
      pushNotice(`Automation started in session ${res.session_id.slice(0, 8)}…`);
      return res.session_id;
    } catch (e) {
      showError(`Failed to run automation: ${String(e)}`);
      return null;
    }
  };

  const handleDeleteSchedule = async (taskId: string) => {
    try {
      await api.deleteSchedule(taskId);
      setSchedules((prev) => prev.filter((s) => s.id !== taskId));
    } catch (e) {
      showError(`Failed to delete automation: ${String(e)}`);
    }
  };

  const handleStartAutomationConversation = async (prefill?: string) => {
    const text = prefill ?? '/automation guide me with creating an  automation ';
    try {
      const sid = await api.createSession();
      await handleSelectSession(sid);
      await api.renameSession(sid, 'Automation');
    } catch {
      if (!activeSessionIdRef.current) {
        await handleNewSession(null);
      }
    }
    setCurrentTab('chat');
    setComposerPrefill(text);
  };

  const handleOpenAutomationSession = (sessionId: string) => {
    setCurrentTab('chat');
    handleSelectSession(sessionId);
  };

  const handleTogglePlugin = async (pluginId: string, enabled: boolean) => {
    try {
      await api.togglePlugin(pluginId, enabled);
      const updated = await api.listPlugins();
      setPlugins(updated);
      const boot = await api.bootstrap(activeSessionIdRef.current);
      setSidebarAgents(boot.sidebar_agents || []);
    } catch (e) {
      showError(`Failed to toggle plugin: ${String(e)}`);
    }
  };

  const handleDeletePlugin = async (pluginId: string) => {
    try {
      await api.deletePlugin(pluginId);
      setPlugins((prev) => prev.filter((p) => p.id !== pluginId));
      const boot = await api.bootstrap(activeSessionIdRef.current);
      setSidebarAgents(boot.sidebar_agents || []);
      pushNotice(`Plugin '${pluginId}' deleted.`);
    } catch (e) {
      showError(`Failed to delete plugin: ${String(e)}`);
    }
  };

  const handleStartPluginConversation = async () => {
    await handleNewSession(null);
    setCurrentTab('chat');
    setComposerPrefill('/plugin help me create a ');
  };

  const handlePluginUpdated = useCallback((updated: PluginSummary) => {
    setPlugins((prev) => {
      const idx = prev.findIndex((p) => p.id === updated.id);
      if (idx === -1) return [...prev, updated];
      const next = [...prev];
      next[idx] = updated;
      return next;
    });
  }, []);

  const handleChatWithPluginAgent = useCallback(
    async (agentId: string) => {
      const matching = plugins.find((p) => p.agent?.id === agentId || p.id === agentId);
      setActiveChatPluginId(matching ? matching.id : null);
      setPluginPanelOpen(Boolean(matching?.has_custom_ui || matching?.panels.length));
      await handleNewSession(agentId);
      setCurrentTab('chat');
    },
    [plugins, handleNewSession]
  );

  const handleEditPluginWithLuna = useCallback(
    async (plugin: PluginSummary) => {
      setActiveChatPluginId(plugin.id);
      setPluginPanelOpen(Boolean(plugin.has_custom_ui || plugin.panels.length));
      await handleNewSession(null);
      setCurrentTab('chat');
      setComposerPrefill(`/plugin update ${plugin.id} (${plugin.path || ''}) to `);
    },
    [handleNewSession]
  );

  const activeSessionItem = sessions.find((s) => s.record.id === activeSessionId);
  const activeSessionPinnedSkills = useMemo(
    () => activeSessionItem?.record.pinned_skills || [],
    [activeSessionItem]
  );
  const effectivePinnedSkills = useMemo(() => {
    const combined = [...globalPinnedSkills];
    for (const s of activeSessionPinnedSkills) {
      if (!combined.some((g) => g.toLowerCase() === s.toLowerCase())) {
        combined.push(s);
      }
    }
    return combined;
  }, [globalPinnedSkills, activeSessionPinnedSkills]);

  // Persistent Tasks-panel todos: authoritative state lives in the session's
  // todo file (GET /api/sessions/:id/todos), NOT in full `todo_list` results
  // in the transcript — mutating replies are now one-line deltas. Fetch on
  // session switch / drawer open, and replay deltas locally for live turns
  // (seeded by the last fetch; `list` snapshots in old transcripts reset it).
  const [serverTodos, setServerTodos] = useState<TodoLine[]>([]);
  const loadServerTodos = useCallback(async (sid: string) => {
    try {
      const res = await api.getTodos(sid);
      if (activeSessionIdRef.current === sid) {
        setServerTodos((res.items || []).map((i: TodoItem) => ({ id: String(i.id), status: i.status, text: i.text })));
      }
    } catch {
      // Drawer falls back to the delta replay below.
    }
  }, []);

  useEffect(() => {
    if (activeSessionId) void loadServerTodos(activeSessionId);
    else setServerTodos([]);
  }, [activeSessionId, loadServerTodos]);

  const latestTodos = useMemo((): TodoLine[] => {
    const byId = new Map<string, string>();
    for (const m of messages) {
      for (const tc of m.tool_calls || []) {
        if (tc.id) byId.set(tc.id, tc.name);
      }
    }
    // Seed from the server snapshot, then replay every todo_list delta in
    // transcript order so mid-turn updates show before the next fetch.
    const rows = new Map<string, TodoLine>(serverTodos.map((r) => [r.id, { ...r }]));
    const order: string[] = serverTodos.map((r) => r.id);
    const upsert = (r: TodoLine) => {
      if (!rows.has(r.id)) order.push(r.id);
      rows.set(r.id, r);
    };
    const parseDelta = (line: string): TodoLine | null => {
      const m = /^\[(\d+)\]\s+(pending|in_progress|done)\s+(.*)$/.exec(line.trim());
      return m ? { id: m[1], status: m[2], text: m[3] } : null;
    };
    const applyOutput = (content: string, isList: boolean) => {
      const lines = (content || '').split('\n');
      const deltaRe = /^\[(\d+)\]\s+(pending|in_progress|done)\s+/;
      if (isList) {
        // Legacy full render / `list` reply: reset to this snapshot.
        rows.clear(); order.length = 0;
        for (const r of parseTodoLines(content)) upsert(r);
        return;
      }
      for (const raw of lines) {
        const line = raw.trim();
        if (!line) continue;
        const added = /^added \[(\d+)\] \(pending\):\s*(.*)$/.exec(line);
        if (added) { upsert({ id: added[1], status: 'pending', text: added[2] }); continue; }
        const removed = /^removed \[(\d+)\]/.exec(line);
        if (removed) { rows.delete(removed[1]); const ix = order.indexOf(removed[1]); if (ix >= 0) order.splice(ix, 1); continue; }
        if (/^cleared all\b/.test(line)) { rows.clear(); order.length = 0; continue; }
        if (/^cleared \d+ done task/.test(line)) {
          // Done rows were dropped server-side; replay can't know which.
          // Keep the map — the next fetch/`list` snapshot reconciles.
          continue;
        }
        if (deltaRe.test(line)) {
          const r = parseDelta(line);
          if (r) upsert(r);
        }
      }
    };
    for (const m of messages) {
      if (m.role === 'tool' && m.tool_call_id && byId.get(m.tool_call_id) === 'todo_list') {
        const content = m.content || '';
        const isList = content.trim() === '[todo list is empty]' || !/^added |^removed |^cleared |^\[\d+\]/.test(content.trim());
        applyOutput(content, isList && !m.is_error);
      }
    }
    // Live (not yet persisted as tool messages) calls: apply by arguments.
    for (const m of messages) {
      for (const tc of m.tool_calls || []) {
        if (tc.name !== 'todo_list') continue;
        const a = (tc.arguments ?? {}) as { action?: string; id?: number | string; status?: string; text?: string; tasks?: string[] };
        if (a.action === 'update' && a.id != null) {
          const id = String(a.id);
          const prev = rows.get(id);
          upsert({ id, status: a.status ?? prev?.status ?? 'pending', text: a.text ?? prev?.text ?? '' });
        } else if (a.action === 'remove' && a.id != null) {
          const id = String(a.id);
          rows.delete(id); const ix = order.indexOf(id); if (ix >= 0) order.splice(ix, 1);
        } else if (a.action === 'clear_done') {
          for (const [id, r] of rows) if (r.status === 'done') rows.delete(id);
          for (let i = order.length - 1; i >= 0; i--) if (!rows.has(order[i])) order.splice(i, 1);
        } else if (a.action === 'clear' || a.action === 'clear_all' || a.action === 'reset') {
          rows.clear(); order.length = 0;
        }
        // `add` rows arrive via their tool-result delta above (ids known only
        // there); pre-result they are reconciled on the next fetch.
      }
    }
    return order.map((id) => rows.get(id)!).filter(Boolean);
  }, [messages, serverTodos]);

  // Re-fetch authoritative todos when the Tasks drawer opens / a turn settles.
  useEffect(() => {
    if (activeDrawer === 'tasks' && activeSessionId) void loadServerTodos(activeSessionId);
  }, [activeDrawer, activeSessionId, loadServerTodos]);

  const sessionPluginId = activeSessionItem?.plugin_agent_id
    ? plugins.find(
        (p) =>
          p.agent?.id === activeSessionItem.plugin_agent_id ||
          p.id === activeSessionItem.plugin_agent_id
      )?.id || null
    : null;
  const resolvedChatPluginId = activeChatPluginId || sessionPluginId;
  const activeChatPlugin = resolvedChatPluginId
    ? plugins.find((p) => p.id === resolvedChatPluginId && p.enabled && p.loaded) || null
    : null;
  const pluginCommands = plugins
    .filter((p) => p.enabled && p.loaded)
    .flatMap((p) =>
      (p.commands || []).map((c) => ({
        pluginId: p.id,
        name: c.name,
        description: c.description,
      }))
    );
  const activeTitle = activeSessionItem
    ? activeSessionItem.record.name ||
      activeSessionItem.record.title ||
      `Session ${activeSessionItem.record.id.slice(0, 7)}`
    : '';
  const activeProvider = activeSessionItem?.record.model?.[0] || defaultProvider;
  const activeModel = activeSessionItem?.record.model?.[1] || defaultModel;

  const activeProviderObj = providers.find((p) => p.id === activeProvider);
  const activeAccount =
    activeProviderObj?.accounts.find((a) => a.is_session_priority) ||
    activeProviderObj?.accounts.find((a) => a.is_priority) ||
    (activeProviderObj?.accounts.length === 1 ? activeProviderObj.accounts[0] : undefined);

  return (
    <div className={`app-container ${zenMode ? 'zen-mode' : ''}`}>
      <Sidebar
        isOpen={sidebarOpen}
        onOpen={() => setSidebarOpen(true)}
        onClose={() => setSidebarOpen(false)}
        currentTab={currentTab}
        onSelectTab={setCurrentTab}
        sessions={sessions}
        activeSessionId={activeSessionId}
        onSelectSession={handleSelectSession}
        onNewSession={handleNewSession}
        onForkSession={handleForkSession}
        onDeleteSession={handleDeleteSession}
        onRenameSession={handleRenameSession}
        sidebarAgents={sidebarAgents}
        workspaceRoot={workspaceRoot}
        onOpenWorkspacePicker={() => setIsWorkspacePickerOpen(true)}
        onOpenSettings={() => {
          setSettingsTab('general');
          setIsSettingsOpen(true);
        }}
        theme={theme}
        onToggleTheme={() => {
          const next = theme === 'dark' ? 'light' : 'dark';
          setTheme(next);
          setWebThemeOverride(next);
          try {
            localStorage.setItem('luna.webTheme.v1', next);
          } catch {
            // ignore quota
          }
          handleUpdateSettings({ theme: next }).catch(() => {});
        }}
      />

      {sidebarOpen && isNarrowViewport && !zenMode && (
        <button
          type="button"
          className="sidebar-scrim"
          aria-label="Close sidebar"
          onClick={() => setSidebarOpen(false)}
        />
      )}

      {sidebarOpen && !zenMode && !isNarrowViewport && (
        <div
          className={`sidebar-resizer ${draggingSidebar ? 'dragging' : ''}`}
          role="separator"
          aria-orientation="vertical"
          aria-label="Resize sidebar"
          title="Drag to resize sidebar (double-click to reset)"
          onMouseDown={() => setDraggingSidebar(true)}
          onDoubleClick={() => {
            setSidebarWidth(260);
            try {
              localStorage.setItem('luna.sidebarWidth.v1', '260');
            } catch {
              // ignore quota
            }
          }}
        />
      )}

      <main className="main-content">
        {!wsConnected && (
          <div className="ws-status-banner" role="status">
            Connection lost — reconnecting… The visible session resyncs automatically on
            reconnect.
          </div>
        )}
        {currentTab === 'chat' && (
          <ChatView
            sessionId={activeSessionId}
            sessionTitle={activeTitle}
            workspaceRoot={workspaceRoot}
            provider={activeProvider}
            model={activeModel}
            accountLabel={activeAccount?.label || null}
            pendingMessages={pendingMessages
              .filter((p) => p.sid === activeSessionId)
              .map((p) => ({ id: p.id, text: p.text, mode: p.mode, images: p.images }))}
            onRemovePendingMessage={(id) => setPendingMessages((prev) => prev.filter((p) => p.id !== id))}
            mode={sessionMode}
            approvalsEnabled={approvalsEnabled}
            reasoningEffort={reasoningEffort}
            contextTokens={contextTokens}
            contextWindow={contextWindow}
            queuedCount={queuedCount}
            artifacts={artifacts}
            goal={goal}
            workers={workers}
            skills={skills}
            pluginCommands={pluginCommands}
            activePlugin={activeChatPlugin}
            sidePanelOpen={sidePanelOpen}
            onToggleSidePanel={() => setSidePanelOpen((v) => !v)}
            sidePanelTab={sidePanelTab}
            onSelectSidePanelTab={setSidePanelTab}
            sidePanelWide={sidePanelWide}
            onToggleSidePanelWide={() => setSidePanelWide((v) => !v)}
            sidePanelWidth={sidePanelWidth}
            onResizeSidePanel={(w) => {
              setSidePanelWidth(w);
              try {
                localStorage.setItem('luna.sidePanelWidth.v1', String(Math.round(w)));
              } catch {
                // ignore quota
              }
            }}
            sidePanelDocs={sidePanelDocs}
            activeSideDocId={activeSideDocId}
            onOpenSideDoc={openSideDoc}
            onSelectSideDoc={setActiveSideDocId}
            onCloseSideDoc={closeSideDoc}
            onArtifactsChange={setArtifacts}
            latestTodos={latestTodos}
            onGoalChange={setGoal}
            onError={showError}
            onPluginUpdated={handlePluginUpdated}
            onEditPluginWithLuna={handleEditPluginWithLuna}
            onNotify={pushNotice}
            theme={theme}
            notices={notices}
            onDismissNotice={(id) => setNotices((prev) => prev.filter((n) => n.id !== id))}
            messages={messages}
            transcriptLoading={transcriptLoading}
            hasEarlierTranscript={hasEarlierTranscript}
            loadingEarlier={loadingEarlier}
            onLoadEarlier={loadEarlierTranscript}
            turnRunning={turnRunning}
            sidebarOpen={sidebarOpen}
            onToggleSidebar={() => setSidebarOpen((v) => !v)}
            contentWidth={contentWidth}
            onCycleContentWidth={cycleContentWidth}
            onOpenCommandPalette={() => setPaletteOpen(true)}
            onOpenInspector={openInspector}
            zenMode={zenMode}
            onToggleZen={() => setZenMode((v) => !v)}
            onOpenShortcuts={() => setShortcutsOpen(true)}
            findOpen={findOpen}
            onToggleFind={() => setFindOpen((v) => !v)}
            onOpenModelPicker={(rect) => {
              setModelPickerAnchor(rect ?? null);
              setModelPickerTarget('session');
              setIsModelPickerOpen(true);
            }}
            onOpenWorkspacePicker={() => setIsWorkspacePickerOpen(true)}
            onOpenDrawer={(tab) => {
              if (tab === 'tasks') {
                setSidePanelTab('tasks');
                setActiveSideDocId(null);
                setSidePanelOpen(true);
              } else if (tab === 'checkpoints') {
                setSidePanelTab('changes');
                setActiveSideDocId(null);
                setSidePanelOpen(true);
              } else if (tab === 'artifacts') {
                setSidePanelTab('artifacts');
                setActiveSideDocId(null);
                setSidePanelOpen(true);
              } else {
                setActiveDrawer(tab);
              }
            }}
            onRenameSession={(name) =>
              activeSessionId && handleRenameSession(activeSessionId, name)
            }
            onCompactSession={handleCompactSession}
            onSummarizeSession={handleSummarizeSession}
            onRememberSession={handleRememberSession}
            onForkSession={() => activeSessionId && handleForkSession(activeSessionId)}
            onNewSession={() => handleNewSession(null)}
            composerPrefill={composerPrefill}
            onClearComposerPrefill={() => setComposerPrefill(null)}
            onSendMessage={handleSendMessage}
            onSlashCommand={handleSlashCommand}
            onInterrupt={handleInterrupt}
            onChangeMode={handleChangeMode}
            onSetApprovals={handleSetApprovals}
            onChangeReasoning={handleChangeReasoning}
            onOpenThinkingPicker={(rect) => {
              const menu = document.querySelector('.thinking-menu');
              if (menu instanceof HTMLElement) menu.focus();
              void rect;
            }}
            pendingApproval={pendingApproval}
            onResolveApproval={handleResolveApproval}
            pendingClarify={pendingClarify}
            onResolveClarify={handleResolveClarify}
            pendingSudo={pendingSudos[0] ?? null}
            onResolveSudo={handleResolveSudo}
            onAskApprovalQuestion={api.askApprovalQuestion.bind(api)}
            pinnedSkills={effectivePinnedSkills}
            onOpenSkillPin={() => setIsSkillPinOpen(true)}
            subagentProgress={subagentProgress}
          />
        )}

        {currentTab === 'automations' && (
          <Suspense fallback={null}>
            <AutomationsView
            tasks={schedules}
            sidebarOpen={sidebarOpen}
            onToggleSidebar={() => setSidebarOpen((v) => !v)}
            onCreateTask={handleCreateSchedule}
            onUpdateTask={handleUpdateSchedule}
            onToggleTask={handleToggleSchedule}
            onRunTask={handleRunSchedule}
            onDeleteTask={handleDeleteSchedule}
            onStartAutomationConversation={handleStartAutomationConversation}
            onOpenSession={handleOpenAutomationSession}
            onRefresh={() => api.listSchedules().then(setSchedules).catch(() => {})}
            />
          </Suspense>
        )}

        {currentTab === 'plugins' && (
          <Suspense fallback={null}>
            <PluginsView
            plugins={plugins}
            theme={theme}
            sidebarOpen={sidebarOpen}
            onToggleSidebar={() => setSidebarOpen((v) => !v)}
            onTogglePlugin={handleTogglePlugin}
            onReloadPlugin={async (id) => {
              try {
                const updated = await api.reloadPlugin(id);
                handlePluginUpdated(updated);
                pushNotice(`Reloaded plugin "${updated.name}".`);
              } catch (e) {
                showError(`Failed to reload plugin: ${String(e)}`);
              }
            }}
            onDeletePlugin={handleDeletePlugin}
            onPluginUpdated={handlePluginUpdated}
            onRefresh={() => api.listPlugins().then(setPlugins).catch(() => {})}
            onStartPluginConversation={handleStartPluginConversation}
            onChatWithAgent={handleChatWithPluginAgent}
            onEditWithLuna={handleEditPluginWithLuna}
            onNotify={pushNotice}
            />
          </Suspense>
        )}

        {currentTab === 'memories' && (
          <Suspense fallback={null}>
            <MemoryNotesView
            sidebarOpen={sidebarOpen}
            onToggleSidebar={() => setSidebarOpen((v) => !v)}
            onSearchMemories={api.searchMemories.bind(api)}
            onSearchNotes={api.searchNotes.bind(api)}
            onGetNote={api.getNote.bind(api)}
            onGetKnowledgeGraph={api.getKnowledgeGraph.bind(api)}
            />
          </Suspense>
        )}

        {currentTab === 'teams' && (
          <Suspense fallback={null}>
            <TeamView
              sidebarOpen={sidebarOpen}
              onToggleSidebar={() => setSidebarOpen((v) => !v)}
              onOpenMemberChat={(sessionId) => {
                setCurrentTab('chat');
                handleSelectSession(sessionId);
              }}
            />
          </Suspense>
        )}
      </main>

      <SessionDrawers
        activeTab={activeDrawer}
        onClose={() => setActiveDrawer(null)}
        sessionId={activeSessionId}
        artifacts={artifacts}
        onArtifactsChange={setArtifacts}
        latestTodos={latestTodos}
        goal={goal}
        onGoalChange={setGoal}
        workers={workers}
        contextTokens={contextTokens}
        contextWindow={contextWindow}
        onNotify={(msg) => pushNotice(msg, 'info')}
        onError={showError}
      />

      {isModelPickerOpen && (
        <Suspense fallback={null}>
          <ModelPickerModal
        isOpen={isModelPickerOpen}
        onClose={() => {
          setIsModelPickerOpen(false);
          setModelPickerAnchor(null);
        }}
        anchorRect={modelPickerAnchor}
        providers={providers}
        activeProvider={activeProvider}
        activeModel={activeModel}
        sessionId={activeSessionId}
        initialTarget={modelPickerTarget}
        onSelectModel={handleSelectModel}
        onRefreshProvider={handleRefreshProvider}
        onSaveCredential={handleSaveCredential}
        onRemoveCredential={handleRemoveCredential}
        onSetPriorityAccount={handleSetPriorityAccount}
        onSetRotationStrategy={handleSetRotationStrategy}
        onResetCooldowns={handleResetCooldowns}
        onAddCustomProvider={handleAddCustomProvider}
        onRemoveCustomProvider={handleRemoveCustomProvider}
          />
        </Suspense>
      )}

      <WorkspaceModal
        isOpen={isWorkspacePickerOpen}
        onClose={() => setIsWorkspacePickerOpen(false)}
        currentWorkspace={workspaceRoot}
        launchWorkspaceRoot={launchWorkspaceRoot}
        onSelectWorkspace={handleSelectWorkspace}
      />

      <SkillPinModal
        isOpen={isSkillPinOpen}
        onClose={() => setIsSkillPinOpen(false)}
        sessionId={activeSessionId}
        skills={skills}
        onPinnedChanged={(res) => {
          setGlobalPinnedSkills(res.global);
          setSessions((prev) =>
            prev.map((s) =>
              s.record.id === activeSessionId
                ? { ...s, record: { ...s.record, pinned_skills: res.session } }
                : s
            )
          );
        }}
      />

      {isSettingsOpen && (
        <Suspense fallback={null}>
          <SettingsModal
        isOpen={isSettingsOpen}
        initialTab={settingsTab}
        onClose={() => setIsSettingsOpen(false)}
        sessionId={activeSessionId}
        providers={providers}
        activeProvider={activeProvider}
        activeModel={activeModel}
        defaultProvider={defaultProvider}
        defaultModel={defaultModel}
        onSelectModel={handleSelectModel}
        onRefreshProvider={handleRefreshProvider}
        compactProvider={compactProvider}
        compactModel={compactModel}
        backgroundProvider={backgroundProvider}
        backgroundModel={backgroundModel}
        approvalProvider={approvalProvider}
        approvalModel={approvalModel}
        instructionsActive={instructionsActive}
        onInstructionsChanged={() => {
          void api
            .listInstructions()
            .then((items) => setInstructionsActive(items.filter((i) => i.active).length))
            .catch(() => {});
          flushHeldDecisionMessage();
        }}
        workspaceRoot={workspaceRoot}
        launchWorkspaceRoot={launchWorkspaceRoot}
        display={displaySettings}
        autoCompact={autoCompact}
        features={features}
        memoryProjectFilter={memoryProjectFilter}
        workers={workers}
        skills={skills}
        mcpServers={mcpServers}
        onOpenModelPicker={(target) => {
          setModelPickerAnchor(null);
          setModelPickerTarget(target);
          setIsModelPickerOpen(true);
        }}
        onOpenWorkspacePicker={() => setIsWorkspacePickerOpen(true)}
        onResetWorkspace={() => handleSelectWorkspace('', 'session', true)}
        onSaveCredential={handleSaveCredential}
        onRemoveCredential={handleRemoveCredential}
        onRemoveCustomProvider={handleRemoveCustomProvider}
        onSetPriorityAccount={handleSetPriorityAccount}
        onSetRotationStrategy={handleSetRotationStrategy}
        onResetCooldowns={handleResetCooldowns}
        onRefreshProviders={refreshProviders}
        onUpdateSettings={handleUpdateSettings}
        onRunRemember={handleRememberSession}
        onSetMemoryScope={async (project) => {
          if (!activeSessionId) return;
          await api.setMemoryScope(activeSessionId, project);
          setMemoryProjectFilter(project);
        }}
        onWorkersChange={setWorkers}
        updateInfo={updateInfo}
        onCheckForUpdates={handleCheckForUpdates}
          />
        </Suspense>
      )}

      <DecisionModelGateModal
        isOpen={decisionGate !== null}
        heldMessage={decisionGate ? decisionGate.draft : ''}
        needsModel={decisionGate?.needsModel ?? false}
        needsInstructions={decisionGate?.needsInstructions ?? false}
        instructionsActive={instructionsActive}
        onClose={() => setDecisionGate(null)}
        onPickModel={() => {
          setModelPickerTarget('approval');
          setModelPickerAnchor(null);
          setIsModelPickerOpen(true);
        }}
        onCloseAndOpenConnect={() => {
          setSettingsTab('accounts');
          setIsSettingsOpen(true);
        }}
        onSaved={() => {
          void api
            .listInstructions()
            .then((items) => setInstructionsActive(items.filter((i) => i.active).length))
            .catch(() => {});
        }}
      />

      <UpdateAvailableModal
        isOpen={isUpdateModalOpen}
        update={updateInfo}
        installing={isUpdating}
        onUpdateNow={handleTriggerUpdate}
        onUpdateLater={handleUpdateLater}
      />

      <CommandPalette
        isOpen={paletteOpen}
        onClose={() => setPaletteOpen(false)}
        sessions={sessions}
        onSelectSession={(id) => {
          handleSelectSession(id);
          setCurrentTab('chat');
        }}
        actions={[
          {
            id: 'new-chat',
            label: 'New Chat',
            description: 'Start a fresh conversation',
            group: 'Actions',
            iconKey: 'zap',
            run: () => handleNewSession(null),
          },
          {
            id: 'find',
            label: 'Find in Conversation',
            group: 'Actions',
            shortcut: 'Ctrl+F',
            iconKey: 'zap',
            run: () => setFindOpen(true),
          },
          {
            id: 'cycle-width',
            label: `Cycle Content Width (${contentWidth})`,
            description: 'Focused → Balanced → Wide → Full',
            group: 'Layout & Theme',
            shortcut: 'Ctrl+Shift+W',
            iconKey: 'width',
            run: cycleContentWidth,
          },
          {
            id: 'zen',
            label: zenMode ? 'Exit Zen Mode' : 'Enter Zen Mode',
            description: 'Hide sidebar and maximize chat canvas',
            group: 'Layout & Theme',
            shortcut: 'Ctrl+Shift+Z',
            iconKey: 'width',
            run: () => setZenMode((v) => !v),
          },
          {
            id: 'theme-studio',
            label: 'Theme & Wave Studio',
            description: 'Edit ~/.luna/appearance.yaml colors & smooth wave live',
            group: 'Layout & Theme',
            iconKey: 'theme',
            run: () => openInspector('theme'),
          },
          {
            id: 'diff',
            label: 'Session Diff Viewer',
            description: 'Inspect git diffs across checkpoint turns',
            group: 'TUI Parity',
            iconKey: 'diff',
            run: () => openInspector('diff'),
          },
          {
            id: 'mcp',
            label: 'MCP Servers & Tools',
            description: 'Inspect connected MCP servers and tool schemas',
            group: 'TUI Parity',
            iconKey: 'mcp',
            run: () => openInspector('mcp'),
          },
          {
            id: 'hooks',
            label: 'Hooks Inspector',
            description: 'View registered user & project hooks',
            group: 'TUI Parity',
            iconKey: 'hooks',
            run: () => openInspector('hooks'),
          },
          {
            id: 'skills',
            label: 'Skills Catalog',
            description: 'Browse all installed Luna skills',
            group: 'TUI Parity',
            iconKey: 'skills',
            run: () => openInspector('skills'),
          },
          {
            id: 'kg',
            label: 'Memory Knowledge Graph & Journal',
            description: 'Reindex, propose cross-links, edit journal',
            group: 'TUI Parity',
            iconKey: 'kg',
            run: () => openInspector('kg'),
          },
          {
            id: 'pair',
            label: 'Pair Mobile Device',
            description: 'Generate pairing token & manage devices',
            group: 'TUI Parity',
            iconKey: 'pair',
            run: () => openInspector('pair'),
          },
          {
            id: 'shortcuts',
            label: 'Keyboard Shortcuts',
            group: 'Actions',
            shortcut: 'Ctrl+/',
            iconKey: 'keys',
            run: () => setShortcutsOpen(true),
          },
        ]}
      />

      <ShortcutsModal isOpen={shortcutsOpen} onClose={() => setShortcutsOpen(false)} />

      {inspectorOpen && (
        <Suspense fallback={null}>
          <ParityInspectorModal
        isOpen={inspectorOpen}
        initialTab={inspectorTab}
        sessionId={activeSessionId}
        onClose={() => setInspectorOpen(false)}
        onNotify={(msg) => pushNotice(msg)}
        themeMode={effectiveThemeMode}
        onSetThemeMode={(mode) => {
          setWebThemeOverride(mode);
          try {
            localStorage.setItem('luna.webTheme.v1', mode);
          } catch {
            // ignore quota
          }
          if (mode === 'dark' || mode === 'light') {
            setTheme(mode);
            handleUpdateSettings({ theme: mode }).catch(() => {});
          }
        }}
        themeVariant={themeVariant}
        onSetThemeVariant={(variant) => {
          setThemeVariant(variant);
          try {
            localStorage.setItem('luna.webVariant.v1', variant);
          } catch {
            // ignore quota
          }
        }}
        contentWidth={contentWidth}
        onSetContentWidth={(w) => {
          setContentWidth(w);
          try {
            localStorage.setItem('luna.contentWidth.v1', w);
          } catch {
            // ignore quota
          }
        }}
        waveSettings={waveSettings}
        onChangeWaveSettings={setWaveSettings}
          />
        </Suspense>
      )}
    </div>
  );
};
