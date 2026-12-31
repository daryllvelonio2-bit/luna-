import type {
  AgentMode,
  AppEvent,
  BootstrapPayload,
  GoalStatus,
  GuiSessionItem,
  HeartbeatPayload,
  JobSummary,
  KnowledgeGraphResponse,
  MemoryFact,
  ModelScope,
  ModelTarget,
  NoteEntry,
  PluginBuilderSpec,
  PluginExecResponse,
  PluginSourceSnapshot,
  PluginSummary,
  ProfileItem,
  ProviderInfo,
  PinnedSkillsResponse,
  UpdateCheckResponse,
  UpdateApplyResponse,
  RotationStrategy,
  ScheduleTask,
  SessionStatePayload,
  SubagentTaskRecord,
  TodoItem,
  ArtifactInfo,
  TranscriptMessageDto,
  TurnDiffItem,
  TokenHarborUsagePayload,
  UsagePayload,
  WorkerProfile,
  WorkspaceBrowseResult,
  PriorityInstructionItem,
} from './types';
import type {
  BrowserApplyPayload,
  BrowserCapturePayload,
  BrowserEditRequest,
  BrowserElementInfo,
  BrowserFramePayload,
  BrowserProxyOpenPayload,
  BrowserStatePayload,
  BrowserVisualChange,
} from './components/browser/types';

/** Thrown when `POST /send` is gated: `auto` needs a decision model + priority instructions. */
export class DecisionModelNotConfiguredError extends Error {
  readonly needs: { decision_model: boolean; instructions: boolean };

  constructor(needs: { decision_model: boolean; instructions: boolean }) {
    super('Auto mode needs a decision model and at least one active /instructions entry.');
    this.name = 'DecisionModelNotConfiguredError';
    this.needs = needs;
  }
}

type EventListener = (event: AppEvent) => void;

type ConnectionListener = (connected: boolean) => void;

/** Control actions accepted by `POST /api/sessions/{id}/tasks/{taskId}/control`. */
export type SubagentControlAction =
  | 'steer'
  | 'queue'
  | 'interrupt'
  | 'talk'
  | 'pause'
  | 'resume'
  | 'resume_full'
  | 'progress';

/** Snapshot returned by a `progress` control call, matching `SubagentProgressSnapshot` in harness-core. */
export interface SubagentProgressSnapshot {
  activity_label: string | null;
  active_tool: string | null;
  tools_started: number;
  tools_finished: number;
  last_activity_at: string | null;
  pending_messages: number;
  paused: boolean;
}

/** Outcome variants returned by `SubagentControlOutcome` in harness-core. */
export type SubagentControlOutcome =
  | 'Queued'
  | 'SteeredNow'
  | 'Interrupted'
  | 'Paused'
  | 'Resumed'
  | 'ResumedWithMessage'
  | 'Killed';

class ApiClient {
  private ws: WebSocket | null = null;
  private listeners: Set<EventListener> = new Set();
  private connectionListeners: Set<ConnectionListener> = new Set();
  private reconnectListeners: Set<() => void> = new Set();
  private reconnectTimer: number | null = null;
  private isConnecting = false;
  private reconnectAttempt = 0;
  private hasOpenedOnce = false;
  private connected = false;

  constructor() {
    this.connectWs();
  }

  private setConnected(connected: boolean) {
    if (this.connected === connected) return;
    this.connected = connected;
    this.connectionListeners.forEach((listener) => listener(connected));
  }

  private connectWs() {
    if (this.isConnecting || (this.ws && this.ws.readyState === WebSocket.OPEN)) {
      return;
    }
    this.isConnecting = true;
    const protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const wsUrl = `${protocol}//${window.location.host}/api/remote.mux`;

    try {
      const ws = new WebSocket(wsUrl);
      this.ws = ws;

      ws.onopen = () => {
        this.isConnecting = false;
        this.reconnectAttempt = 0;
        if (this.reconnectTimer) {
          window.clearTimeout(this.reconnectTimer);
          this.reconnectTimer = null;
        }
        const isReconnect = this.hasOpenedOnce;
        this.hasOpenedOnce = true;
        this.setConnected(true);
        if (isReconnect) {
          this.reconnectListeners.forEach((listener) => listener());
        }
      };

      ws.onmessage = (event) => {
        try {
          const parsed = JSON.parse(event.data) as AppEvent;
          this.listeners.forEach((listener) => {
            try {
              listener(parsed);
            } catch (err) {
              console.error('Error in event listener', err);
            }
          });
        } catch (e) {
          console.error('Failed to parse websocket message', e);
        }
      };

      ws.onclose = () => {
        this.isConnecting = false;
        this.ws = null;
        this.setConnected(false);
        this.scheduleReconnect();
      };

      ws.onerror = () => {
        this.isConnecting = false;
      };
    } catch {
      this.isConnecting = false;
      this.scheduleReconnect();
    }
  }

  private scheduleReconnect() {
    if (this.reconnectTimer) return;
    // Exponential backoff (1s, 2s, 4s, … capped at 30s) with ±20% jitter so a
    // restarting server is not hammered at a fixed rate.
    const base = Math.min(30_000, 1000 * 2 ** this.reconnectAttempt);
    this.reconnectAttempt += 1;
    const delay = base * (0.8 + Math.random() * 0.4);
    this.reconnectTimer = window.setTimeout(() => {
      this.reconnectTimer = null;
      this.connectWs();
    }, delay);
  }

  public subscribeEvents(cb: EventListener): () => void {
    this.listeners.add(cb);
    return () => {
      this.listeners.delete(cb);
    };
  }

  public subscribeConnection(cb: ConnectionListener): () => void {
    this.connectionListeners.add(cb);
    cb(this.connected);
    return () => {
      this.connectionListeners.delete(cb);
    };
  }

  /** Fires on every successful reconnect after the first connect, so callers can resync. */
  public subscribeReconnect(cb: () => void): () => void {
    this.reconnectListeners.add(cb);
    return () => {
      this.reconnectListeners.delete(cb);
    };
  }

  private async request<T>(path: string, options?: RequestInit): Promise<T> {
    const res = await fetch(path, {
      ...options,
      headers: {
        'Content-Type': 'application/json',
        ...(options?.headers || {}),
      },
      credentials: 'same-origin',
    });

    const text = await res.text();
    if (!res.ok) {
      let errMsg = `Request failed: ${res.status} ${res.statusText}`;
      if (text) {
        try {
          const body = JSON.parse(text);
          if (body.error === 'decision_model_not_configured' && body.needs) {
            throw new DecisionModelNotConfiguredError({
              decision_model: !!body.needs.decision_model,
              instructions: !!body.needs.instructions,
            });
          }
          errMsg = body.message || body.error || text;
        } catch (e) {
          if (e instanceof DecisionModelNotConfiguredError) throw e;
          errMsg = /<!doctype/i.test(text.slice(0, 64)) || text.trimStart().startsWith('<')
            ? `Request failed: ${res.status} ${res.statusText} (unexpected HTML response — session may have expired; reload the page)`
            : text;
        }
      }
      throw new Error(errMsg);
    }

    if (!text) {
      return undefined as T;
    }
    try {
      return JSON.parse(text) as T;
    } catch {
      // A 200 HTML body here means the SPA fallback answered instead of the
      // API (expired session cookie / wrong route). Surface that clearly
      // instead of the raw "Unexpected token '<' … is not valid JSON".
      const preview = text.slice(0, 200);
      throw new Error(
        `Unexpected non-JSON response from ${path} (${res.status}): the server returned HTML instead of data. Your session may have expired — reload the page and sign in again via the launch URL. Preview: ${preview}`,
      );
    }
  }

  public async bootstrap(sessionId?: string | null): Promise<BootstrapPayload> {
    const q = sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : '';
    return this.request<BootstrapPayload>(`/api/bootstrap${q}`);
  }

  public async listSessions(limit = 150): Promise<GuiSessionItem[]> {
    return this.request<GuiSessionItem[]>(`/api/sessions?limit=${limit}`);
  }

  public async createSession(pluginAgentId?: string | null): Promise<string> {
    const res = await this.request<{ session_id: string }>('/api/sessions', {
      method: 'POST',
      body: JSON.stringify({ plugin_agent_id: pluginAgentId ?? null }),
    });
    return res.session_id;
  }

  public async getTranscript(
    sessionId: string,
    limit = 150,
    beforeSeq?: number
  ): Promise<TranscriptMessageDto[]> {
    const before =
      beforeSeq !== undefined && beforeSeq > 0 ? `&before_seq=${beforeSeq}` : '';
    return this.request<TranscriptMessageDto[]>(
      `/api/sessions/${encodeURIComponent(sessionId)}/transcript?limit=${limit}${before}`
    );
  }

  public async listArtifacts(sessionId: string): Promise<ArtifactInfo[]> {
    return this.request<ArtifactInfo[]>(
      `/api/sessions/${encodeURIComponent(sessionId)}/artifacts`
    );
  }

  /** URL of one artifact's bytes, for `<img src>` / download links (cookie-authenticated). */
  public artifactContentUrl(sessionId: string, artifactId: string): string {
    return `/api/sessions/${encodeURIComponent(sessionId)}/artifacts/${encodeURIComponent(artifactId)}/content`;
  }

  public async deleteArtifact(sessionId: string, artifactId: string): Promise<void> {
    await this.request<void>(
      `/api/sessions/${encodeURIComponent(sessionId)}/artifacts/${encodeURIComponent(artifactId)}`,
      { method: 'DELETE' }
    );
  }

  public async sendMessage(
    sessionId: string,
    message: string,
    opts?: {
      images?: string[];
      mode?: 'steer' | 'queue' | 'continue';
      pluginAgentId?: string | null;
    }
  ): Promise<void> {
    return this.request<void>(`/api/sessions/${encodeURIComponent(sessionId)}/send`, {
      method: 'POST',
      body: JSON.stringify({
        message,
        images: opts?.images ?? [],
        mode: opts?.mode ?? null,
        plugin_agent_id: opts?.pluginAgentId ?? null,
      }),
    });
  }

  public async interrupt(sessionId: string): Promise<void> {
    return this.request<void>(`/api/sessions/${encodeURIComponent(sessionId)}/interrupt`, {
      method: 'POST',
    });
  }

  public async renameSession(sessionId: string, name: string): Promise<void> {
    return this.request<void>(`/api/sessions/${encodeURIComponent(sessionId)}/rename`, {
      method: 'POST',
      body: JSON.stringify({ name }),
    });
  }

  public async forkSession(sessionId: string): Promise<string> {
    const res = await this.request<{ session_id: string }>(
      `/api/sessions/${encodeURIComponent(sessionId)}/fork`,
      { method: 'POST' }
    );
    return res.session_id;
  }

  public async deleteSession(sessionId: string): Promise<void> {
    return this.request<void>(`/api/sessions/${encodeURIComponent(sessionId)}`, {
      method: 'DELETE',
    });
  }

  public async getSessionState(sessionId: string): Promise<SessionStatePayload> {
    return this.request<SessionStatePayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/state`
    );
  }

  public async setSessionMode(
    sessionId: string,
    mode: AgentMode
  ): Promise<{ mode: AgentMode; working_mode?: AgentMode; approvals_enabled?: boolean }> {
    return this.request<{ mode: AgentMode; working_mode?: AgentMode; approvals_enabled?: boolean }>(
      `/api/sessions/${encodeURIComponent(sessionId)}/mode`,
      {
        method: 'POST',
        body: JSON.stringify({ mode }),
      }
    );
  }

  public async setSessionApprovals(
    sessionId: string,
    enabled: boolean
  ): Promise<{ working_mode: AgentMode; approvals_enabled: boolean; policy: string }> {
    return this.request<{ working_mode: AgentMode; approvals_enabled: boolean; policy: string }>(
      `/api/sessions/${encodeURIComponent(sessionId)}/approvals`,
      {
        method: 'POST',
        body: JSON.stringify({ enabled }),
      }
    );
  }

  public async setSessionReasoning(
    sessionId: string,
    effort: string | null
  ): Promise<{ reasoning_effort: string | null }> {
    return this.request<{ reasoning_effort: string | null }>(
      `/api/sessions/${encodeURIComponent(sessionId)}/reasoning`,
      {
        method: 'POST',
        body: JSON.stringify({ effort }),
      }
    );
  }

  public async compactSession(
    sessionId: string
  ): Promise<{ accepted: boolean; session_id: string; compacting: boolean }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/compact`, {
      method: 'POST',
    });
  }

  public async summarizeSession(
    sessionId: string
  ): Promise<{ session_id: string; summary: string }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/summarize`, {
      method: 'POST',
    });
  }

  public async rememberSession(
    sessionId: string
  ): Promise<{ memories: number; notes: number; summary: string }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/remember`, {
      method: 'POST',
    });
  }

  public async setMemoryScope(
    sessionId: string,
    project: string | null
  ): Promise<{ memory_project_filter: string | null }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/memory-scope`, {
      method: 'POST',
      body: JSON.stringify({ project }),
    });
  }

  public async getTodos(sessionId: string): Promise<{ items: TodoItem[] }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/todos`);
  }

  public async mutateTodo(
    sessionId: string,
    payload: { action: string; id?: number; text?: string; status?: string }
  ): Promise<{ items: TodoItem[] }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/todos`, {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  public async listCheckpoints(sessionId: string): Promise<{ turns: TurnDiffItem[] }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/checkpoints`);
  }

  public async rewindCheckpoint(
    sessionId: string,
    seq: number
  ): Promise<{ restored: string[]; deleted: string[]; skipped: string[] }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/rewind`, {
      method: 'POST',
      body: JSON.stringify({ seq }),
    });
  }

  public async manageGoal(
    sessionId: string,
    action: 'start' | 'stop',
    objective?: string,
    maxIterations?: number
  ): Promise<{ goal?: GoalStatus; stopped?: boolean }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/goal`, {
      method: 'POST',
      body: JSON.stringify({
        action,
        objective,
        max_iterations: maxIterations,
      }),
    });
  }

  public async listTasks(
    sessionId: string
  ): Promise<{ subagents: SubagentTaskRecord[]; jobs: JobSummary[]; goal: GoalStatus | null }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/tasks`);
  }

  public async killTask(
    sessionId: string,
    taskId: string,
    kind: 'subagent' | 'job'
  ): Promise<{ killed: boolean }> {
    return this.request(
      `/api/sessions/${encodeURIComponent(sessionId)}/tasks/${encodeURIComponent(taskId)}/kill`,
      {
        method: 'POST',
        body: JSON.stringify({ kind }),
      }
    );
  }

  public async controlTask(
    sessionId: string,
    taskId: string,
    action: SubagentControlAction,
    text?: string
  ): Promise<{ outcome: SubagentControlOutcome | null } | { progress: SubagentProgressSnapshot | null }> {
    return this.request(
      `/api/sessions/${encodeURIComponent(sessionId)}/tasks/${encodeURIComponent(taskId)}/control`,
      {
        method: 'POST',
        body: JSON.stringify({ action, text }),
      }
    );
  }

  public async runWorker(
    sessionId: string,
    workerName: string,
    task: string,
    images?: string[]
  ): Promise<{ task_id: string; child_session_id: string; worker: string; provider: string; model: string }> {
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/worker`, {
      method: 'POST',
      body: JSON.stringify({ worker_name: workerName, task, images }),
    });
  }

  public async resolveApproval(
    sessionId: string,
    decision: 'run' | 'deny' | 'run_with_args' | 'deny_with_feedback',
    argumentsJson?: unknown,
    feedback?: string,
    requestId?: string
  ): Promise<void> {
    return this.request<void>(`/api/sessions/${encodeURIComponent(sessionId)}/approval`, {
      method: 'POST',
      body: JSON.stringify({
        request_id: requestId,
        decision,
        arguments: argumentsJson,
        feedback,
      }),
    });
  }

  public async resolveClarify(
    sessionId: string,
    answers: Array<string | string[]>,
    requestId?: string
  ): Promise<void> {
    return this.request<void>(`/api/sessions/${encodeURIComponent(sessionId)}/clarify`, {
      method: 'POST',
      body: JSON.stringify({ request_id: requestId, answers }),
    });
  }

  public async resolveSudo(
    sessionId: string,
    password: string | null,
    requestId?: string
  ): Promise<void> {
    return this.request<void>(`/api/sessions/${encodeURIComponent(sessionId)}/sudo`, {
      method: 'POST',
      body: JSON.stringify({ request_id: requestId, password }),
    });
  }

  public async askApprovalQuestion(
    toolName: string | null,
    target: string | null,
    question: string
  ): Promise<string> {
    const res = await this.request<{ reply: string }>('/api/approval/question', {
      method: 'POST',
      body: JSON.stringify({ tool_name: toolName, target, question }),
    });
    return res.reply;
  }

  public async getProviders(sessionId?: string | null): Promise<ProviderInfo[]> {
    const q = sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : '';
    return this.request<ProviderInfo[]>(`/api/providers${q}`);
  }

  public async refreshProviderModels(
    providerId: string,
    credentialId?: string,
    force = true
  ): Promise<string[]> {
    const params = new URLSearchParams();
    if (credentialId) params.set('credential_id', credentialId);
    if (!force) params.set('force', 'false');
    const qs = params.toString();
    return this.request<string[]>(
      `/api/providers/${encodeURIComponent(providerId)}/refresh${qs ? `?${qs}` : ''}`,
      {
        method: 'POST',
      }
    );
  }

  public async warmProvider(
    providerId: string,
    model?: string,
    sessionId?: string | null
  ): Promise<{ provider_id: string; status: string }> {
    return this.request<{ provider_id: string; status: string }>(
      `/api/providers/${encodeURIComponent(providerId)}/warm`,
      {
        method: 'POST',
        body: JSON.stringify({ model, session_id: sessionId || undefined }),
      }
    );
  }

  public async setDefaultModel(
    provider: string,
    model: string,
    sessionId?: string | null,
    scope: ModelScope = 'session',
    target: ModelTarget = 'session'
  ): Promise<{ provider: string; model: string; scope: string; target: string }> {
    return this.request('/api/models/default', {
      method: 'POST',
      body: JSON.stringify({
        provider,
        model,
        session_id: sessionId ?? null,
        scope,
        target,
      }),
    });
  }

  public async browseWorkspace(path?: string): Promise<WorkspaceBrowseResult> {
    const q = path ? `?path=${encodeURIComponent(path)}` : '';
    return this.request<WorkspaceBrowseResult>(`/api/workspace/browse${q}`);
  }

  public async setWorkspace(
    path: string,
    scope: 'session' | 'global' = 'session',
    reset = false
  ): Promise<{ workspace_root: string }> {
    return this.request<{ workspace_root: string }>('/api/workspace', {
      method: 'POST',
      body: JSON.stringify({ path, scope, reset }),
    });
  }

  public async saveCredential(
    provider: string,
    apiKey: string,
    label?: string,
    isPriority = true
  ): Promise<void> {
    return this.request<void>('/api/credentials', {
      method: 'POST',
      body: JSON.stringify({
        provider,
        api_key: apiKey,
        label: label || undefined,
        is_priority: isPriority,
      }),
    });
  }

  public async removeCredential(provider: string, credentialId: string): Promise<void> {
    return this.request<void>(
      `/api/credentials/${encodeURIComponent(provider)}/${encodeURIComponent(credentialId)}`,
      { method: 'DELETE' }
    );
  }

  public async setPriorityCredential(
    provider: string,
    credentialId: string,
    scope: 'session' | 'global',
    sessionId?: string | null
  ): Promise<void> {
    return this.request<void>(`/api/credentials/${encodeURIComponent(provider)}/priority`, {
      method: 'POST',
      body: JSON.stringify({
        credential_id: credentialId,
        scope,
        session_id: sessionId ?? null,
      }),
    });
  }

  public async clearPriorityCredential(
    provider: string,
    credentialId: string | null,
    scope: 'session' | 'global',
    sessionId?: string | null
  ): Promise<void> {
    return this.request<void>(`/api/credentials/${encodeURIComponent(provider)}/priority`, {
      method: 'DELETE',
      body: JSON.stringify({
        credential_id: credentialId,
        scope,
        session_id: sessionId ?? null,
      }),
    });
  }

  public async setRotationStrategy(provider: string, strategy: RotationStrategy): Promise<void> {
    return this.request<void>(`/api/credentials/${encodeURIComponent(provider)}/strategy`, {
      method: 'POST',
      body: JSON.stringify({ strategy }),
    });
  }

  public async resetCooldowns(provider?: string): Promise<{ reset_count: number }> {
    return this.request('/api/credentials/reset-cooldowns', {
      method: 'POST',
      body: JSON.stringify({ provider: provider ?? null }),
    });
  }

  public async importCredentials(
    kind: 'opencode' | 'codex'
  ): Promise<{ imported: string[] }> {
    return this.request('/api/credentials/import', {
      method: 'POST',
      body: JSON.stringify({ kind }),
    });
  }

  public async addCustomProvider(payload: {
    id: string;
    base_url: string;
    api_key?: string;
    label?: string;
    context_window?: number;
  }): Promise<{ id: string; base_url: string }> {
    return this.request('/api/providers/custom', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  /** Delete a custom provider everywhere (config override + credential pool). */
  public async removeCustomProvider(providerId: string): Promise<{ ok: boolean; id: string }> {
    return this.request(`/api/providers/custom/${encodeURIComponent(providerId)}`, {
      method: 'DELETE',
    });
  }

  public async getUsage(sessionId?: string | null): Promise<UsagePayload> {
    const q = sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : '';
    return this.request<UsagePayload>(`/api/usage${q}`);
  }

  public async getTokenHarborUsage(): Promise<TokenHarborUsagePayload> {
    return this.request<TokenHarborUsagePayload>('/api/providers/tokenharbor/usage');
  }

  public async updateSettings(payload: {
    theme?: 'dark' | 'light';
    auto_collapse?: boolean;
    auto_hide_thinking?: boolean;
    block_limit?: number | null;
    auto_compact_enabled?: boolean;
    auto_compact_threshold?: number;
    auto_compact_percent?: number;
    memory_enabled?: boolean;
    notes_enabled?: boolean;
    skills_enabled?: boolean;
    mcp_enabled?: boolean;
    memory_mode?: 'session' | 'background';
    session_id?: string | null;
  }): Promise<void> {
    return this.request<void>('/api/settings', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  public async listInstructions(): Promise<PriorityInstructionItem[]> {
    return this.request<PriorityInstructionItem[]>('/api/instructions');
  }

  public async addInstruction(body: string): Promise<PriorityInstructionItem> {
    return this.request<PriorityInstructionItem>('/api/instructions', {
      method: 'POST',
      body: JSON.stringify({ body, active: true }),
    });
  }

  public async updateInstruction(
    id: string,
    patch: { body?: string; active?: boolean }
  ): Promise<void> {
    return this.request<void>(`/api/instructions/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(patch),
    });
  }

  public async deleteInstruction(id: string): Promise<void> {
    return this.request<void>(`/api/instructions/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  public async upsertWorker(payload: {
    name: string;
    provider: string;
    model: string;
    reasoning_effort?: string | null;
  }): Promise<{ workers: Record<string, WorkerProfile> }> {
    return this.request('/api/workers', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  public async deleteWorker(name: string): Promise<{ workers: Record<string, WorkerProfile> }> {
    return this.request(`/api/workers/${encodeURIComponent(name)}`, {
      method: 'DELETE',
    });
  }

  public async listProfiles(): Promise<{ profiles: ProfileItem[] }> {
    return this.request('/api/profiles');
  }

  public async createProfile(payload: {
    name: string;
    summary?: string;
    persona?: string;
    behavior?: string;
  }): Promise<void> {
    return this.request('/api/profiles', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  public async deleteProfile(name: string): Promise<void> {
    return this.request(`/api/profiles/${encodeURIComponent(name)}`, {
      method: 'DELETE',
    });
  }

  public async getHeartbeat(sessionId?: string | null): Promise<HeartbeatPayload> {
    const q = sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : '';
    return this.request<HeartbeatPayload>(`/api/heartbeat${q}`);
  }

  public async listPlugins(): Promise<PluginSummary[]> {
    return this.request<PluginSummary[]>('/api/plugins');
  }

  public async getPlugin(pluginId: string): Promise<PluginSummary> {
    return this.request<PluginSummary>(`/api/plugins/${encodeURIComponent(pluginId)}`);
  }

  public async getPluginSource(pluginId: string): Promise<PluginSourceSnapshot> {
    return this.request<PluginSourceSnapshot>(
      `/api/plugins/${encodeURIComponent(pluginId)}/source`
    );
  }

  public async reloadPlugin(pluginId: string): Promise<PluginSummary> {
    return this.request<PluginSummary>(`/api/plugins/${encodeURIComponent(pluginId)}/reload`, {
      method: 'POST',
    });
  }

  public async runPluginCommand(
    pluginId: string,
    commandName: string,
    args?: Record<string, unknown>
  ): Promise<PluginExecResponse> {
    return this.request<PluginExecResponse>(
      `/api/plugins/${encodeURIComponent(pluginId)}/commands/${encodeURIComponent(commandName)}`,
      {
        method: 'POST',
        body: JSON.stringify(args || {}),
      }
    );
  }

  public async runPluginTool(
    pluginId: string,
    toolName: string,
    args?: Record<string, unknown>
  ): Promise<PluginExecResponse> {
    return this.request<PluginExecResponse>(
      `/api/plugins/${encodeURIComponent(pluginId)}/tools/${encodeURIComponent(toolName)}`,
      {
        method: 'POST',
        body: JSON.stringify(args || {}),
      }
    );
  }

  public async getPluginSettings(pluginId: string): Promise<Record<string, unknown>> {
    return this.request<Record<string, unknown>>(
      `/api/plugins/${encodeURIComponent(pluginId)}/settings`
    );
  }

  public async updatePluginSettings(
    pluginId: string,
    patch: Record<string, unknown>
  ): Promise<PluginSummary> {
    return this.request<PluginSummary>(
      `/api/plugins/${encodeURIComponent(pluginId)}/settings`,
      {
        method: 'POST',
        body: JSON.stringify(patch),
      }
    );
  }

  public async createPluginFromSpec(spec: PluginBuilderSpec): Promise<void> {
    return this.request<void>('/api/plugins/build', {
      method: 'POST',
      body: JSON.stringify(spec),
    });
  }

  public async togglePlugin(pluginId: string, enabled: boolean): Promise<void> {
    return this.request<void>(`/api/plugins/${encodeURIComponent(pluginId)}/toggle`, {
      method: 'POST',
      body: JSON.stringify({ enabled }),
    });
  }

  public async deletePlugin(pluginId: string): Promise<void> {
    return this.request<void>(`/api/plugins/${encodeURIComponent(pluginId)}`, {
      method: 'DELETE',
    });
  }

  public async listSchedules(): Promise<ScheduleTask[]> {
    return this.request<ScheduleTask[]>('/api/schedules');
  }

  public async createSchedule(payload: {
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
  }): Promise<ScheduleTask> {
    return this.request<ScheduleTask>('/api/schedules', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  public async updateSchedule(
    taskId: string,
    payload: {
      name?: string;
      instruction?: string;
      rule?: string;
      paused?: boolean;
      target?: 'new_session_each_run' | 'single_new_session' | 'existing_session';
      session_id?: string;
      require_approval?: boolean;
      profile?: string;
      execution_mode?: 'scheduled' | 'continuous';
      active_window?: string;
      trigger_command?: string;
      trigger_logic?: string;
    }
  ): Promise<ScheduleTask> {
    return this.request<ScheduleTask>(`/api/schedules/${encodeURIComponent(taskId)}`, {
      method: 'PUT',
      body: JSON.stringify(payload),
    });
  }

  public async toggleSchedule(taskId: string, paused: boolean): Promise<ScheduleTask> {
    return this.request<ScheduleTask>(`/api/schedules/${encodeURIComponent(taskId)}/toggle`, {
      method: 'POST',
      body: JSON.stringify({ paused }),
    });
  }

  public async runSchedule(
    taskId: string
  ): Promise<{ task_id: string; session_id: string; status: string }> {
    return this.request<{ task_id: string; session_id: string; status: string }>(
      `/api/schedules/${encodeURIComponent(taskId)}/run`,
      {
        method: 'POST',
      }
    );
  }

  public async deleteSchedule(taskId: string): Promise<void> {
    return this.request<void>(`/api/schedules/${encodeURIComponent(taskId)}`, {
      method: 'DELETE',
    });
  }

  public async searchMemories(q: string): Promise<MemoryFact[]> {
    return this.request<MemoryFact[]>(`/api/memories?q=${encodeURIComponent(q)}`);
  }

  public async searchNotes(q: string): Promise<NoteEntry[]> {
    return this.request<NoteEntry[]>(`/api/notes?q=${encodeURIComponent(q)}`);
  }

  public async getNote(noteId: string): Promise<NoteEntry> {
    return this.request<NoteEntry>(`/api/notes/${encodeURIComponent(noteId)}`);
  }

  public async getKnowledgeGraph(q = ''): Promise<KnowledgeGraphResponse> {
    const qs = q.trim() ? `?q=${encodeURIComponent(q.trim())}` : '';
    return this.request<KnowledgeGraphResponse>(`/api/knowledge-graph${qs}`);
  }

  public async getPinnedSkills(sessionId?: string): Promise<PinnedSkillsResponse> {
    const q = sessionId ? `?session_id=${encodeURIComponent(sessionId)}` : '';
    return this.request<PinnedSkillsResponse>(`/api/skills/pinned${q}`);
  }

  public async pinSkills(
    skills: string[],
    scope: 'session' | 'global',
    sessionId?: string
  ): Promise<PinnedSkillsResponse> {
    return this.request<PinnedSkillsResponse>('/api/skills/pin', {
      method: 'POST',
      body: JSON.stringify({ skills, scope, session_id: sessionId }),
    });
  }

  public async unpinSkill(
    skill: string,
    scope?: 'session' | 'global' | 'both',
    sessionId?: string
  ): Promise<PinnedSkillsResponse> {
    return this.request<PinnedSkillsResponse>('/api/skills/unpin', {
      method: 'POST',
      body: JSON.stringify({ skill, scope, session_id: sessionId }),
    });
  }

  public async checkUpdate(): Promise<UpdateCheckResponse> {
    return this.request<UpdateCheckResponse>('/api/update');
  }

  public async applyUpdate(): Promise<UpdateApplyResponse> {
    return this.request<UpdateApplyResponse>('/api/update', {
      method: 'POST',
    });
  }

  // ---- TUI Parity & Advanced Backend Routes ------------------------------

  public async getHooks(): Promise<{ hooks: Array<Record<string, unknown>>; user_file?: string; project_file?: string }> {
    return this.request('/api/hooks');
  }

  public async getMcpServers(): Promise<{ servers: Array<Record<string, unknown>> }> {
    return this.request('/api/mcp');
  }

  public async getMcpTools(): Promise<{ tools: Array<Record<string, unknown>> }> {
    return this.request('/api/mcp/tools');
  }

  public async getSkillsCatalog(): Promise<{ skills: Array<Record<string, unknown>> }> {
    return this.request('/api/skills');
  }

  public async getSessionDiff(
    sessionId: string,
    statOnly = false
  ): Promise<{ session_id: string; turns: Array<Record<string, unknown>> }> {
    const qs = statOnly ? '?stat=true' : '';
    return this.request(`/api/sessions/${encodeURIComponent(sessionId)}/diff${qs}`);
  }

  public async linkNoteProject(slug: string, root: string): Promise<Record<string, unknown>> {
    return this.request(`/api/notes/projects/${encodeURIComponent(slug)}/link`, {
      method: 'POST',
      body: JSON.stringify({ root }),
    });
  }

  public async getAppearance(): Promise<{ path: string; exists: boolean; yaml: string }> {
    return this.request('/api/appearance');
  }

  public async saveAppearance(yaml: string): Promise<{ ok: boolean; path: string; bytes: number }> {
    return this.request('/api/appearance', {
      method: 'POST',
      body: JSON.stringify({ yaml }),
    });
  }

  public async createMobilePairing(): Promise<Record<string, unknown>> {
    return this.request('/api/mobile/pairing', { method: 'POST' });
  }

  public async listMobileDevices(): Promise<Record<string, unknown>> {
    return this.request('/api/mobile/devices');
  }

  public async revokeMobileDevice(deviceId: string): Promise<Record<string, unknown>> {
    return this.request(`/api/mobile/devices/${encodeURIComponent(deviceId)}`, {
      method: 'DELETE',
    });
  }

  public async getMemoryKgStats(): Promise<Record<string, unknown>> {
    return this.request('/api/memory/kg/stats');
  }

  public async getMemoryKg(q = ''): Promise<Record<string, unknown>> {
    const qs = q.trim() ? `?q=${encodeURIComponent(q.trim())}` : '';
    return this.request(`/api/memory/kg${qs}`);
  }

  public async getMemoryJournal(): Promise<Record<string, unknown>> {
    return this.request('/api/memory/journal');
  }

  public async writeMemoryJournal(content: string): Promise<Record<string, unknown>> {
    return this.request('/api/memory/journal', {
      method: 'POST',
      body: JSON.stringify({ content }),
    });
  }

  public async getMemoryRules(): Promise<Record<string, unknown>> {
    return this.request('/api/memory/rules');
  }

  public async reindexMemory(): Promise<Record<string, unknown>> {
    return this.request('/api/memory/reindex', { method: 'POST' });
  }

  public async listMemoryCrosslinks(): Promise<Record<string, unknown>> {
    return this.request('/api/memory/crosslinks');
  }

  public async proposeMemoryCrosslinks(): Promise<Record<string, unknown>> {
    return this.request('/api/memory/crosslinks/propose', { method: 'POST' });
  }

  public async listTeams(): Promise<{ teams: import('./types').TeamManifest[] }> {
    return this.request('/api/teams');
  }

  public async getTeam(name: string): Promise<import('./types').TeamDetailPayload> {
    return this.request(`/api/teams/${encodeURIComponent(name)}`);
  }

  public async sendTeamOrchestrator(
    name: string,
    prompt: string,
  ): Promise<{ ok: boolean; member: string; status: string; session_id: string }> {
    return this.request(`/api/teams/${encodeURIComponent(name)}/orchestrator/send`, {
      method: 'POST',
      body: JSON.stringify({ prompt }),
    });
  }

  public async saveTeamBoard(
    teamName: string,
    content: string,
  ): Promise<{ ok: boolean; board: string }> {
    return this.request(`/api/teams/${encodeURIComponent(teamName)}/board`, {
      method: 'POST',
      body: JSON.stringify({ content, append: false }),
    });
  }

  public async synthesizeSpeech(text: string): Promise<Blob> {
    const res = await fetch('/api/voice/tts', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ text }),
    });
    if (!res.ok) {
      throw new Error(`TTS failed (${res.status})`);
    }
    return res.blob();
  }

  public async browserState(sessionId: string): Promise<BrowserStatePayload> {
    return this.request<BrowserStatePayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/state`
    );
  }

  public async browserProxyOpen(
    sessionId: string,
    url: string,
    allowPublic?: boolean
  ): Promise<BrowserProxyOpenPayload> {
    return this.request<BrowserProxyOpenPayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/proxy/open`,
      {
        method: 'POST',
        body: JSON.stringify({ url, allow_public: allowPublic }),
      }
    );
  }

  public async browserProxyMeta(
    sessionId: string,
    meta: {
      url?: string;
      title?: string;
      changes_count?: number;
      viewport_width?: number;
      viewport_height?: number;
    }
  ): Promise<{ ok: boolean }> {
    return this.request<{ ok: boolean }>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/proxy/meta`,
      {
        method: 'POST',
        body: JSON.stringify(meta),
      }
    );
  }

  public async browserOpen(
    sessionId: string,
    url: string,
    allowPublic?: boolean
  ): Promise<BrowserFramePayload> {
    return this.request<BrowserFramePayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/open`,
      {
        method: 'POST',
        body: JSON.stringify({ url, allow_public: allowPublic }),
      }
    );
  }

  public async browserNav(
    sessionId: string,
    action: 'back' | 'forward' | 'reload'
  ): Promise<BrowserFramePayload> {
    return this.request<BrowserFramePayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/nav`,
      {
        method: 'POST',
        body: JSON.stringify({ action }),
      }
    );
  }

  public async browserViewport(
    sessionId: string,
    width: number,
    height: number
  ): Promise<BrowserFramePayload> {
    return this.request<BrowserFramePayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/viewport`,
      {
        method: 'POST',
        body: JSON.stringify({ width, height }),
      }
    );
  }

  public async browserFrame(sessionId: string): Promise<BrowserFramePayload> {
    return this.request<BrowserFramePayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/frame`
    );
  }

  public async browserInteract(
    sessionId: string,
    payload: {
      kind: 'click' | 'dblclick' | 'wheel' | 'type' | 'press';
      x?: number;
      y?: number;
      dx?: number;
      dy?: number;
      text?: string;
      key?: string;
    }
  ): Promise<BrowserFramePayload> {
    return this.request<BrowserFramePayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/interact`,
      {
        method: 'POST',
        body: JSON.stringify(payload),
      }
    );
  }

  public async browserCapture(
    sessionId: string,
    payload: {
      mode: 'element' | 'region';
      x: number;
      y: number;
      width?: number;
      height?: number;
      note?: string;
      element?: BrowserElementInfo | null;
      url?: string;
      title?: string;
      viewport_width?: number;
      viewport_height?: number;
      scroll_x?: number;
      scroll_y?: number;
    }
  ): Promise<BrowserCapturePayload> {
    return this.request<BrowserCapturePayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/capture`,
      {
        method: 'POST',
        body: JSON.stringify(payload),
      }
    );
  }

  public async browserEditorSelect(
    sessionId: string,
    x: number,
    y: number
  ): Promise<BrowserFramePayload> {
    return this.request<BrowserFramePayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/editor/select`,
      {
        method: 'POST',
        body: JSON.stringify({ x, y }),
      }
    );
  }

  public async browserEditorEdit(
    sessionId: string,
    payload: BrowserEditRequest
  ): Promise<BrowserFramePayload> {
    return this.request<BrowserFramePayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/editor/edit`,
      {
        method: 'POST',
        body: JSON.stringify(payload),
      }
    );
  }

  public async browserEditorApply(
    sessionId: string,
    note?: string,
    inline?: {
      url?: string;
      title?: string;
      changes?: BrowserVisualChange[];
      viewport_width?: number;
      viewport_height?: number;
      scroll_x?: number;
      scroll_y?: number;
    }
  ): Promise<BrowserApplyPayload> {
    return this.request<BrowserApplyPayload>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/editor/apply`,
      {
        method: 'POST',
        body: JSON.stringify({
          note: note || undefined,
          ...inline,
        }),
      }
    );
  }

  public async browserClose(sessionId: string): Promise<{ closed: boolean }> {
    return this.request<{ closed: boolean }>(
      `/api/sessions/${encodeURIComponent(sessionId)}/browser/close`,
      {
        method: 'POST',
      }
    );
  }

  public async readWorkspaceFile(
    sessionId: string,
    path: string
  ): Promise<{
    path: string;
    display_path: string;
    content: string;
    language: string;
    truncated: boolean;
    bytes: number;
  }> {
    return this.request(
      `/api/sessions/${encodeURIComponent(sessionId)}/file?path=${encodeURIComponent(path)}`
    );
  }
}

export const api = new ApiClient();
