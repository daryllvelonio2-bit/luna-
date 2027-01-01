import React, { useEffect, useState } from 'react';
import {
  AppWindow,
  Check,
  Copy,
  FileText,
  GitBranch,
  Globe,
  Image as ImageIcon,
  Layers,
  Maximize2,
  Minimize2,
  Terminal,
  X,
} from 'lucide-react';
import { api } from '../api';
import type {
  ArtifactInfo,
  GoalStatus,
  PluginSummary,
  WorkerProfile,
} from '../types';
import { BrowserPanel } from './browser/BrowserPanel';
import type { BrowserPendingAttachment } from './browser/types';
import { copyToClipboard, MarkdownContent } from './MarkdownContent';
import { PluginWorkspace } from './PluginWorkspace';
import { SessionDrawers, type ActiveDrawerTab } from './SessionDrawers';
import type { TodoLine } from './ChatView';

export type SidePanelTab = 'browser' | 'tasks' | 'changes' | 'artifacts' | 'plugin';

export type SidePanelDoc =
  | {
      id: string;
      kind: 'file';
      title: string;
      path: string;
    }
  | {
      id: string;
      kind: 'diff';
      title: string;
      path: string;
      oldStr: string;
      newStr: string;
      hunks?: Array<{ oldStr: string; newStr: string }>;
      output?: string;
      isError?: boolean;
    }
  | {
      id: string;
      kind: 'output';
      title: string;
      content: string;
      isError?: boolean;
    };

interface SidePanelProps {
  sessionId: string;
  activeTab: SidePanelTab;
  onSelectTab: (tab: SidePanelTab) => void;
  openDocs: SidePanelDoc[];
  activeDocId: string | null;
  onSelectDoc: (id: string | null) => void;
  onCloseDoc: (id: string) => void;
  wide: boolean;
  onToggleWide: () => void;
  onClose: () => void;
  // Browser
  onAttachBrowserCapture: (attachment: BrowserPendingAttachment) => void;
  onSendBrowserCapture: (text: string, images: string[]) => void;
  // Drawers shared state
  artifacts: ArtifactInfo[];
  onArtifactsChange: (items: ArtifactInfo[]) => void;
  latestTodos: TodoLine[];
  goal: GoalStatus | null;
  onGoalChange: (goal: GoalStatus | null) => void;
  workers: Record<string, WorkerProfile>;
  contextTokens: number;
  contextWindow: number;
  runningTaskCount?: number;
  isAgentWorking?: boolean;
  // Plugin
  activePlugin: PluginSummary | null;
  theme: 'dark' | 'light';
  onPluginUpdated?: (updated: PluginSummary) => void;
  onEditPluginWithLuna?: (plugin: PluginSummary) => void;
  onSendToChat: (msg: string) => void;
  onNotify?: (msg: string, kind?: 'info' | 'err') => void;
  onError?: (msg: string) => void;
}

function diffLines(oldStr: string, newStr: string): Array<{ kind: 'add' | 'del' | 'ctx'; text: string }> {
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

const FileDocViewer: React.FC<{ sessionId: string; path: string }> = ({ sessionId, path }) => {
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [data, setData] = useState<{
    display_path: string;
    content: string;
    language: string;
    truncated: boolean;
    bytes: number;
  } | null>(null);
  const [rawMode, setRawMode] = useState(false);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    api
      .readWorkspaceFile(sessionId, path)
      .then((res) => {
        if (!cancelled) {
          setData(res);
          setRawMode(res.language !== 'markdown');
        }
      })
      .catch((e) => {
        if (!cancelled) setError(e instanceof Error ? e.message : String(e));
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, path]);

  if (loading) return <div className="side-doc-empty">Loading {path}…</div>;
  if (error) return <div className="side-doc-empty side-doc-err">{error}</div>;
  if (!data) return null;

  const isMd = data.language === 'markdown';
  const crumbs = data.display_path.split('/').filter(Boolean);
  const lines = data.content.split('\n');

  return (
    <div className="side-doc-view">
      <div className="side-doc-bar">
        <div className="side-doc-crumbs" title={data.display_path}>
          {crumbs.map((seg, i) => (
            <React.Fragment key={`${seg}-${i}`}>
              {i > 0 && <span className="side-doc-sep">›</span>}
              <span className={i === crumbs.length - 1 ? 'side-doc-leaf' : ''}>{seg}</span>
            </React.Fragment>
          ))}
        </div>
        <div className="side-doc-actions">
          {isMd && (
            <button
              type="button"
              className="side-doc-btn"
              onClick={() => setRawMode((v) => !v)}
            >
              {rawMode ? 'Rendered' : 'Raw'}
            </button>
          )}
          <button
            type="button"
            className="side-doc-btn"
            onClick={() => {
              void copyToClipboard(data.content).then(() => {
                setCopied(true);
                window.setTimeout(() => setCopied(false), 1500);
              });
            }}
          >
            {copied ? <Check size={12} /> : <Copy size={12} />}
            <span>{copied ? 'Copied' : 'Copy'}</span>
          </button>
        </div>
      </div>

      {data.truncated && (
        <div className="side-doc-note">Preview truncated to 512 KB.</div>
      )}

      <div className="side-doc-scroll">
        {isMd && !rawMode ? (
          <div className="side-doc-md">
            <MarkdownContent content={data.content} />
          </div>
        ) : (
          <div className="side-code-lines" role="region" aria-label={data.display_path}>
            {lines.map((line, idx) => (
              <div key={idx} className="side-code-line">
                <span className="side-code-ln tabular-nums">{idx + 1}</span>
                <span className="side-code-tx">{line || ' '}</span>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
};

export const SidePanel: React.FC<SidePanelProps> = React.memo(({
  sessionId,
  activeTab,
  onSelectTab,
  openDocs,
  activeDocId,
  onSelectDoc,
  onCloseDoc,
  wide,
  onToggleWide,
  onClose,
  onAttachBrowserCapture,
  onSendBrowserCapture,
  artifacts,
  onArtifactsChange,
  latestTodos,
  goal,
  onGoalChange,
  workers,
  contextTokens,
  contextWindow,
  runningTaskCount = 0,
  isAgentWorking = false,
  activePlugin,
  theme,
  onPluginUpdated,
  onEditPluginWithLuna,
  onSendToChat,
  onNotify,
  onError,
}) => {
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [browserMounted, setBrowserMounted] = useState(activeTab === 'browser');

  useEffect(() => {
    if (activeTab === 'browser' && !activeDocId) {
      setBrowserMounted(true);
    }
  }, [activeTab, activeDocId]);

  const activeDoc = activeDocId ? openDocs.find((d) => d.id === activeDocId) ?? null : null;
  const showBrowser = !activeDoc && activeTab === 'browser';
  const showPlugin = !activeDoc && activeTab === 'plugin' && Boolean(activePlugin);

  const drawerTab: ActiveDrawerTab = activeDoc
    ? null
    : activeTab === 'tasks'
      ? 'tasks'
      : activeTab === 'changes'
        ? 'checkpoints'
        : activeTab === 'artifacts'
          ? 'artifacts'
          : null;

  const hasPluginUi = Boolean(activePlugin?.has_custom_ui || activePlugin?.panels?.length);

  return (
    <div className="side-panel">
      {/* Compact single-row subheader */}
      <div className="side-panel-header">
        <div className="side-panel-tabs" role="tablist" aria-label="Side panel views">
          <button
            type="button"
            role="tab"
            aria-selected={showBrowser}
            className={`side-panel-tab ${showBrowser ? 'active' : ''}`}
            onClick={() => {
              onSelectDoc(null);
              onSelectTab('browser');
            }}
            title="Built-in browser & visual editor"
          >
            <Globe size={13} />
            <span>Browser</span>
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={!activeDoc && activeTab === 'tasks'}
            className={`side-panel-tab ${!activeDoc && activeTab === 'tasks' ? 'active' : ''}`}
            onClick={() => {
              onSelectDoc(null);
              onSelectTab('tasks');
            }}
            title="Background tasks, subagents, goal loop & todos"
          >
            <Layers size={13} />
            <span>Tasks</span>
            {runningTaskCount > 0 && (
              <span className="side-tab-badge tabular-nums">{runningTaskCount}</span>
            )}
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={!activeDoc && activeTab === 'changes'}
            className={`side-panel-tab ${!activeDoc && activeTab === 'changes' ? 'active' : ''}`}
            onClick={() => {
              onSelectDoc(null);
              onSelectTab('changes');
            }}
            title="File diffs & checkpoints"
          >
            <GitBranch size={13} />
            <span>Diffs</span>
          </button>

          <button
            type="button"
            role="tab"
            aria-selected={!activeDoc && activeTab === 'artifacts'}
            className={`side-panel-tab ${!activeDoc && activeTab === 'artifacts' ? 'active' : ''}`}
            onClick={() => {
              onSelectDoc(null);
              onSelectTab('artifacts');
            }}
            title="Screenshots & images"
          >
            <ImageIcon size={13} />
            <span>Media</span>
            {artifacts.length > 0 && (
              <span className="side-tab-count tabular-nums">{artifacts.length}</span>
            )}
          </button>

          {hasPluginUi && activePlugin && (
            <button
              type="button"
              role="tab"
              aria-selected={showPlugin}
              className={`side-panel-tab ${showPlugin ? 'active' : ''}`}
              onClick={() => {
                onSelectDoc(null);
                onSelectTab('plugin');
              }}
              title={activePlugin.name}
            >
              <AppWindow size={13} />
              <span>UI</span>
            </button>
          )}
        </div>

        <div className="side-panel-controls">
          <button
            type="button"
            className="side-icon-btn"
            onClick={onToggleWide}
            title={wide ? 'Balanced split' : 'Widen panel'}
            aria-label={wide ? 'Balanced split' : 'Widen panel'}
          >
            {wide ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
          </button>
          <button
            type="button"
            className="side-icon-btn"
            onClick={onClose}
            title="Close side panel"
            aria-label="Close side panel"
          >
            <X size={14} />
          </button>
        </div>
      </div>

      {/* Dynamic closable strip for opened files, diffs, and task outputs */}
      {openDocs.length > 0 && (
        <div className="side-doc-strip" role="tablist" aria-label="Open documents">
          {openDocs.map((doc) => (
            <div
              key={doc.id}
              className={`side-doc-chip ${activeDoc?.id === doc.id ? 'active' : ''}`}
            >
              <button
                type="button"
                className="side-doc-chip-btn"
                onClick={() => onSelectDoc(doc.id)}
                title={doc.title}
              >
                {doc.kind === 'diff' ? (
                  <GitBranch size={11} />
                ) : doc.kind === 'output' ? (
                  <Terminal size={11} />
                ) : (
                  <FileText size={11} />
                )}
                <span>{doc.title}</span>
              </button>
              <button
                type="button"
                className="side-doc-chip-x"
                aria-label={`Close ${doc.title}`}
                onClick={() => onCloseDoc(doc.id)}
              >
                <X size={11} />
              </button>
            </div>
          ))}
        </div>
      )}

      {/* Body */}
      <div className="side-panel-body">
        {/* Keep BrowserPanel mounted while SidePanel is open for 0ms tab switching;
            pause CDP screencast when viewing another tab so CPU/GPU stay idle. */}
        {browserMounted && (
          <div
            className="side-panel-slot"
            style={{ display: showBrowser ? 'flex' : 'none' }}
          >
            <BrowserPanel
              sessionId={sessionId}
              wide={wide}
              onToggleWide={onToggleWide}
              onClose={onClose}
              onAttachCapture={onAttachBrowserCapture}
              onSendCapture={onSendBrowserCapture}
              onNotify={onNotify}
              embedded={true}
              paused={!showBrowser}
              isAgentWorking={isAgentWorking}
            />
          </div>
        )}

        {drawerTab && (
          <div className="side-panel-slot">
            <SessionDrawers
              embedded={true}
              activeTab={drawerTab}
              onClose={onClose}
              sessionId={sessionId}
              artifacts={artifacts}
              onArtifactsChange={onArtifactsChange}
              latestTodos={latestTodos}
              goal={goal}
              onGoalChange={onGoalChange}
              workers={workers}
              contextTokens={contextTokens}
              contextWindow={contextWindow}
              onNotify={(msg) => onNotify?.(msg, 'info')}
              onError={(msg) => onError?.(msg)}
            />
          </div>
        )}

        {showPlugin && activePlugin && (
          <div className="side-panel-slot">
            <PluginWorkspace
              plugin={activePlugin}
              theme={theme}
              compact={true}
              onPluginUpdated={(u) => onPluginUpdated?.(u)}
              onBackOrClose={onClose}
              onEditWithLuna={onEditPluginWithLuna}
              onSendToChat={onSendToChat}
              onNotify={(msg, kind) => onNotify?.(msg, kind)}
            />
          </div>
        )}

        {activeDoc && activeDoc.kind === 'file' && (
          <div className="side-panel-slot">
            <FileDocViewer sessionId={sessionId} path={activeDoc.path} />
          </div>
        )}

        {activeDoc && activeDoc.kind === 'diff' && (
          <div className="side-panel-slot">
            <div className="side-doc-view">
              <div className="side-doc-bar">
                <div className="side-doc-crumbs" title={activeDoc.path}>
                  <span className="side-doc-leaf">{activeDoc.path}</span>
                </div>
                <button
                  type="button"
                  className="side-doc-btn"
                  onClick={() => {
                    const hunks = activeDoc.hunks?.length
                      ? activeDoc.hunks
                      : [{ oldStr: activeDoc.oldStr, newStr: activeDoc.newStr }];
                    const text = activeDoc.output || hunks
                      .map((h) => `${h.oldStr}\n---\n${h.newStr}`)
                      .join('\n===\n');
                    void copyToClipboard(text).then(() => {
                      setCopiedId(activeDoc.id);
                      window.setTimeout(() => setCopiedId(null), 1500);
                    });
                  }}
                >
                  {copiedId === activeDoc.id ? <Check size={12} /> : <Copy size={12} />}
                  <span>{copiedId === activeDoc.id ? 'Copied' : 'Copy'}</span>
                </button>
              </div>
              <div className="side-doc-scroll">
                <div className={`patch-diff ${activeDoc.isError ? 'is-error' : ''}`}>
                  {(activeDoc.hunks?.length
                    ? activeDoc.hunks
                    : [{ oldStr: activeDoc.oldStr, newStr: activeDoc.newStr }]
                  ).flatMap((hunk, hunkIndex) => {
                    const rows = diffLines(hunk.oldStr, hunk.newStr);
                    return hunkIndex === 0
                      ? rows
                      : [{ kind: 'ctx' as const, text: `── edit ${hunkIndex + 1} ──` }, ...rows];
                  }).map((r, i) => (
                    <div key={i} className={`diff-row is-${r.kind}`}>
                      <span className="diff-sign">
                        {r.kind === 'add' ? '+' : r.kind === 'del' ? '−' : ''}
                      </span>
                      <span className="diff-code">{r.text || ' '}</span>
                    </div>
                  ))}
                </div>
                {activeDoc.output && (
                  <pre className="side-doc-output-tail">{activeDoc.output}</pre>
                )}
              </div>
            </div>
          </div>
        )}

        {activeDoc && activeDoc.kind === 'output' && (
          <div className="side-panel-slot">
            <div className="side-doc-view">
              <div className="side-doc-bar">
                <div className="side-doc-crumbs">
                  <span className="side-doc-leaf">{activeDoc.title}</span>
                  {activeDoc.isError && <span className="ag-step-err">Failed</span>}
                </div>
                <button
                  type="button"
                  className="side-doc-btn"
                  onClick={() => {
                    void copyToClipboard(activeDoc.content).then(() => {
                      setCopiedId(activeDoc.id);
                      window.setTimeout(() => setCopiedId(null), 1500);
                    });
                  }}
                >
                  {copiedId === activeDoc.id ? <Check size={12} /> : <Copy size={12} />}
                  <span>{copiedId === activeDoc.id ? 'Copied' : 'Copy'}</span>
                </button>
              </div>
              <div className="side-doc-scroll">
                <pre className={`side-doc-pre ${activeDoc.isError ? 'is-error' : ''}`}>
                  {activeDoc.content || 'No output recorded.'}
                </pre>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
});
