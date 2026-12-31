export interface SessionRecord {
  id: string;
  created_at: string;
  updated_at: string;
  title: string;
  name: string;
  message_count: number;
  model: [string, string] | null;
  compact_model: [string, string] | null;
  credential_priorities?: Record<string, string>;
  pinned_skills?: string[];
}

export interface GuiSessionItem {
  record: SessionRecord;
  plugin_agent_id?: string | null;
}

export interface ToolCallItem {
  id: string;
  name: string;
  arguments: unknown;
}

export interface TranscriptMessageDto {
  /** Stored sequence number (stable key + pagination cursor); absent on optimistic rows. */
  seq?: number;
  role: string;
  content?: string | null;
  reasoning?: string | null;
  tool_calls: ToolCallItem[];
  tool_call_id?: string | null;
  is_error?: boolean;
  is_summary?: boolean;
  /** Folded into a compaction summary for the model; still part of the visible record. */
  is_compacted?: boolean;
  usage?: {
    prompt_tokens: number;
    completion_tokens: number;
    total_tokens: number;
    cached_tokens: number;
  } | null;
}

/** One screenshot/image recorded for a session (metadata only; bytes come from the
 * artifact content route). Artifacts are never sent in the prompt automatically —
 * the model fetches one on demand with `view_artifact`. */
export interface ArtifactInfo {
  id: string;
  session_id: string;
  kind: 'screenshot' | 'image' | string;
  source: string;
  label: string;
  path?: string | null;
  mime: string;
  width?: number | null;
  height?: number | null;
  size_bytes: number;
  tool_call_id?: string | null;
  created_at: string;
}

export interface AccountInfo {
  id: string;
  label: string;
  is_priority: boolean;
  is_session_priority: boolean;
  usage_count: number;
  last_used?: string | null;
  is_temporarily_disabled: boolean;
}

export interface ProviderInfo {
  id: string;
  display_name: string;
  configured: boolean;
  models: string[];
  accounts: AccountInfo[];
  rotation_strategy: RotationStrategy;
  is_custom?: boolean;
  base_url?: string | null;
  /** Aggregate credential usage across accounts, or derived client-side. */
  usage_count?: number;
  /** Most recent account activity (ISO timestamp), or derived client-side. */
  last_used?: string | null;
  /** True for local headless CLI providers (`agy-cli`, `claude-cli`, `codex-cli`). */
  is_cli?: boolean;
  cli_installed?: boolean;
  cli_status?: string | null;
  protocol_label?: string | null;
  install_hint?: string | null;
}

/** Provider usage aggregates for “most used first” ordering. */
export function providerUsage(p: ProviderInfo): { used: number; lastUsedMs: number } {
  const used = typeof p.usage_count === 'number' ? p.usage_count : p.accounts.reduce((n, a) => n + (a.usage_count || 0), 0);
  const last = p.last_used || p.accounts.reduce<string | null>((acc, a) => {
    if (!a.last_used) return acc;
    return !acc || a.last_used > acc ? a.last_used : acc;
  }, null);
  const lastUsedMs = last ? Date.parse(last) || 0 : 0;
  return { used, lastUsedMs };
}

/** Active provider first, then most-used, then most-recently-used. */
export function compareProvidersMostUsed(a: ProviderInfo, b: ProviderInfo, activeProvider?: string): number {
  if (activeProvider) {
    if (a.id === activeProvider && b.id !== activeProvider) return -1;
    if (b.id === activeProvider && a.id !== activeProvider) return 1;
  }
  const au = providerUsage(a);
  const bu = providerUsage(b);
  if (bu.used !== au.used) return bu.used - au.used;
  if (bu.lastUsedMs !== au.lastUsedMs) return bu.lastUsedMs - au.lastUsedMs;
  return a.display_name.localeCompare(b.display_name);
}

/** A provider is usable when it's an installed CLI, configured, or has an account. */
export function isProviderConfigured(p: ProviderInfo): boolean {
  if (p.is_cli) return Boolean(p.cli_installed);
  return p.configured || p.accounts.length > 0;
}

export type RotationStrategy =
  | 'round_robin'
  | 'fill_first'
  | 'least_used'
  | 'random'
  | 'never';

export type AgentMode = 'default' | 'work' | 'plan';

export type ReasoningEffort =
  | 'off'
  | 'minimal'
  | 'low'
  | 'medium'
  | 'high'
  | 'xhigh'
  | 'max';

export type ModelTarget = 'session' | 'default' | 'compact' | 'bgsaver' | 'approval';
export type ModelScope = 'session' | 'global';

export interface PluginAgentEntry {
  plugin_id?: string;
  id: string;
  name: string;
  description: string;
  icon?: string;
  system_prompt?: string;
  model?: string | null;
  registered_tools?: string[];
  panel_ids?: string[];
  tools?: string[];
  default_provider?: string;
  default_model?: string;
}

export type PluginWidget =
  | {
      kind: 'stat_card';
      id: string;
      label: string;
      value: string;
      subtitle?: string | null;
    }
  | {
      kind: 'table';
      id: string;
      title: string;
      columns: string[];
      rows: string[][];
    }
  | {
      kind: 'action_button';
      id: string;
      label: string;
      action: string;
      variant?: string | null;
      args?: unknown;
    }
  | {
      kind: 'input_action';
      id: string;
      label: string;
      placeholder?: string | null;
      button_label: string;
      action: string;
      arg_name?: string | null;
      variant?: string | null;
    }
  | {
      kind: 'progress';
      id: string;
      label: string;
      value: number;
      max: number;
      subtitle?: string | null;
    }
  | {
      kind: 'markdown';
      id: string;
      content: string;
    }
  | {
      kind: 'key_value';
      id: string;
      items: Array<[string, string]>;
    }
  | {
      kind: 'html';
      id: string;
      content: string;
    };

export interface PluginUiPanel {
  plugin_id: string;
  id: string;
  title: string;
  icon?: string | null;
  widgets: PluginWidget[];
}

export interface PluginConfigField {
  key: string;
  label: string;
  field_type: string;
  description?: string;
  default_value?: unknown;
}

export interface PluginToolDescriptor {
  name: string;
  description: string;
  parameters: Record<string, unknown>;
  mutating: boolean;
}

export interface PluginSummary {
  id: string;
  name: string;
  version: string;
  description: string;
  enabled: boolean;
  loaded: boolean;
  builtin: boolean;
  scope?: string;
  path?: string;
  last_error?: string | null;
  has_custom_ui?: boolean;
  ui_entry?: string | null;
  tools: string[];
  tool_schemas?: PluginToolDescriptor[];
  commands: Array<{ plugin_id: string; name: string; description: string }>;
  agent?: PluginAgentEntry | null;
  panels: PluginUiPanel[];
  schedules: Array<{ id: string; name: string; rule: string }>;
  settings?: Record<string, unknown>;
  config_schema?: PluginConfigField[];
}

export interface PluginExecResponse {
  ok: boolean;
  output: string;
  summary?: PluginSummary | null;
}

export interface PluginSourceSnapshot {
  manifest: Record<string, unknown>;
  ts_source: string;
  ui_files: Record<string, string>;
}

export type DeliveryTarget =
  | { kind: 'new_session_each_run' }
  | { kind: 'single_new_session'; session_id?: string | null }
  | { kind: 'existing_session'; session_id: string };

export interface DeliveryReceipt {
  delivered_at: string;
  session_id: string;
  status: string;
  summary: string;
}

export type ExecutionMode = 'scheduled' | 'continuous';

export interface ScheduleTask {
  id: string;
  name: string;
  instruction: string;
  rule: string;
  delivery_target: DeliveryTarget;
  plugin_id?: string | null;
  require_approval?: boolean;
  profile?: string | null;
  execution_mode?: ExecutionMode;
  active_window?: string | null;
  trigger_command?: string | null;
  trigger_logic?: string | null;
  paused: boolean;
  completed: boolean;
  last_run_at?: string | null;
  next_run_at?: string | null;
  created_at: string;
  updated_at: string;
  history: DeliveryReceipt[];
}

export interface MemoryFact {
  id?: string;
  subject?: string;
  predicate?: string;
  object?: string;
  name?: string | null;
  path?: string | null;
  category?: string;
  confidence?: number;
  text: string;
  created_at?: string;
  updated_at?: string;
}

export interface NoteEntry {
  id?: string;
  title: string;
  body?: string;
  summary_pointer?: string;
  tags?: string[];
  project?: string | null;
  path?: string;
  created_at?: string;
  updated_at?: string;
}

export interface KnowledgeNodeMeta {
  subject?: string | null;
  predicate?: string | null;
  object?: string | null;
  path?: string | null;
  confidence?: number | null;
  project?: string | null;
}

export interface KnowledgeNode {
  id: string;
  kind: 'memory' | 'note' | 'hub' | 'tag' | 'concept';
  label: string;
  subtitle: string;
  category: string;
  cluster: number;
  degree: number;
  ref_id?: string | null;
  updated_at?: string | null;
  preview: string;
  tags: string[];
  meta: KnowledgeNodeMeta;
}

export interface KnowledgeEdge {
  id: string;
  source: string;
  target: string;
  relation: string;
  confidence: string;
  weight: number;
  reason: string;
}

export interface KnowledgeCluster {
  id: number;
  label: string;
  node_count: number;
}

export interface KnowledgeStats {
  total_memories: number;
  total_notes: number;
  total_hubs: number;
  total_tags: number;
  total_concepts: number;
  total_nodes: number;
  total_edges: number;
}

export interface KnowledgeGraphResponse {
  nodes: KnowledgeNode[];
  edges: KnowledgeEdge[];
  clusters: KnowledgeCluster[];
  stats: KnowledgeStats;
  memories?: MemoryFact[];
  notes?: NoteEntry[];
}

export interface ApprovalRequestPayload {
  request_id?: string;
  tool?: string;
  tool_name?: string;
  call_id?: string;
  target?: string | null;
  diff?: string | null;
  arguments: unknown;
  /** Why this reached you instead of the auto decider (timeout/error/unconfigured). */
  fallback_reason?: string | null;
}

export interface ClarifyItem {
  question: string;
  choices?: string[];
}

export interface SudoRequestPayload {
  request_id: string;
  session_id: string;
  command: string;
}

export interface ClarifyRequestPayload {
  request_id?: string;
  question?: string;
  choices?: string[];
  questions?: ClarifyItem[];
}

export interface WorkspaceBrowseEntry {
  name: string;
  path: string;
}

export interface WorkspaceBrowseResult {
  current: string;
  parent: string | null;
  home: string | null;
  entries: WorkspaceBrowseEntry[];
}

export interface DisplaySettings {
  theme: 'dark' | 'light';
  auto_collapse: boolean;
  auto_hide_thinking: boolean;
  block_limit?: number | null;
}

export interface AutoCompactSettings {
  enabled: boolean;
  threshold: number;
  percent: number;
}

export interface FeatureFlags {
  memory: boolean;
  notes: boolean;
  skills: boolean;
  mcp: boolean;
  memory_mode: 'session' | 'background';
}

export interface WorkerProfile {
  provider: string;
  model: string;
  reasoning_effort?: string | null;
}

export interface SkillSummary {
  name: string;
  description: string;
  source: string;
}

export interface McpServerSummary {
  name: string;
  command: string;
  enabled: boolean;
}

export interface TodoItem {
  id: number;
  text: string;
  status: 'pending' | 'in_progress' | 'done';
}

export interface GoalStatus {
  objective: string;
  iteration: number;
  max_iterations: number;
  running: boolean;
}

export interface SessionStatePayload {
  mode: AgentMode;
  working_mode?: AgentMode;
  approvals_enabled?: boolean;
  reasoning_effort: string | null;
  context_tokens: number;
  context_window: number;
  memory_project_filter: string | null;
  goal: GoalStatus | null;
  queued_messages: string[];
  todos: TodoItem[];
  turn_running: boolean;
}

export interface FileDiffItem {
  path: string;
  kind: 'created' | 'modified' | 'deleted' | 'unchanged';
  additions: number;
  deletions: number;
  diff: string;
  note?: string | null;
}

export interface TurnDiffItem {
  seq: number;
  session_id: string;
  created_at: string;
  prompt?: string | null;
  files: FileDiffItem[];
  unrecorded?: Array<{ path: string; kind: string }>;
}

export interface SubagentTaskRecord {
  id: string;
  goal: string;
  context?: string | null;
  parent_session?: string | null;
  // Serde externally-tagged enum: "Running" | { Paused: { since } } |
  // { Completed: { reply, finished_at } } | { Failed: { error, finished_at } }.
  // Legacy/internal `{ status }` objects are still tolerated at runtime by
  // SessionDrawers' formatter, but the daemon shape is canonical here.
  status:
    | 'Running'
    | { Paused: { since: string } }
    | { Completed: { reply: string; finished_at: string } }
    | { Failed: { error: string; finished_at: string } }
    | string;
  started_at: string;
  log_path?: string;
}

export interface JobSummary {
  id: string;
  command: string;
  workdir: string;
  status: string;
  elapsed_secs: number;
  log_path: string;
}

/** Live subagent activity pushed over the event stream (`subagent_progress`). */
export interface SubagentProgressInfo {
  activity: string;
  ts: number;
}

export interface UsageTotals {
  turns: number;
  ok_turns: number;
  prompt_tokens: number;
  completion_tokens: number;
  total_tokens: number;
  cached_tokens: number;
  cost_usd: number;
  unpriced_turns: number;
  duration_ms: number;
  tool_calls: number;
  denied_calls: number;
}

export interface UsagePayload {
  enabled: boolean;
  session: UsageTotals | null;
  global: UsageTotals;
  by_model: Array<{ key: string; totals: UsageTotals }>;
}

export interface TokenHarborAccount {
  credentialId: string;
  label: string;
  usedPct: number;
  exhausted: boolean;
  onPlan: boolean;
  planName?: string | null;
  planUsedPct: number;
  planExhausted: boolean;
  activated: boolean;
  resetAt?: string | null;
  modelsEnabled: boolean;
  models: string[];
}

export interface TokenHarborUsagePayload {
  provider: string;
  accounts: TokenHarborAccount[];
  distinctKeys: number;
  exhaustedCount: number;
  availableCount: number;
  freeUsedPct: number;
  planUsedPct?: number | null;
  nextResetAt?: string | null;
  incomplete: boolean;
  fetchedAt: string;
  error?: string | null;
  primaryUsedPct?: number | null;
}

export interface ProfileItem {
  name: string;
  summary: string;
  builtin: boolean;
  persona?: string | null;
  behavior?: string | null;
}

export interface HeartbeatPayload {
  pid: number;
  rss_mb?: number | null;
  workspace_root: string;
  git?: { branch: string; dirty: number } | null;
  active_sessions: number;
  session_busy: boolean;
  tools_count: number;
  tools: string[];
  skills_count: number;
  mcp_servers_count: number;
  context_tokens: number;
}

/** One priority instruction (`instructions.json`; shared with the TUI `/instructions`). */
export interface PriorityInstructionItem {
  id: string;
  body: string;
  active: boolean;
}

export interface BootstrapPayload {
  workspace_root: string;
  launch_workspace_root?: string;
  default_provider: string;
  default_model: string;
  compact_provider?: string | null;
  compact_model?: string | null;
  background_provider?: string | null;
  background_model?: string | null;
  approval_provider?: string | null;
  approval_model?: string | null;
  /** Active priority instructions the `auto` decider enforces (0 = `auto` is gated). */
  instructions_active?: number;
  sessions: GuiSessionItem[];
  sidebar_agents: PluginAgentEntry[];
  providers: ProviderInfo[];
  theme: 'dark' | 'light';
  approval_mode: string;
  display?: DisplaySettings;
  auto_compact?: AutoCompactSettings;
  features?: FeatureFlags;
  workers?: Record<string, WorkerProfile>;
  skills?: SkillSummary[];
  mcp_servers?: McpServerSummary[];
  pinned_skills?: string[];
  /** Route-availability flags (mobile parity); `voice` is always false. */
  capabilities?: Record<string, boolean>;
}

export interface PinnedSkillItem {
  name: string;
  scope: 'global' | 'session';
  description: string;
}

export interface PinnedSkillsResponse {
  global: string[];
  session: string[];
  all: string[];
  items: PinnedSkillItem[];
}

export interface UpdateCheckResponse {
  current_version: string;
  latest_version: string;
  has_update: boolean;
  release_url: string;
  /** The release's published notes, shown in the update popup's expansion. */
  release_notes: string;
}

export interface UpdateApplyResponse {
  success: boolean;
  message: string;
}

export type AppEvent =
  | { kind: 'turn_started'; session_id: string; query: string }
  | {
      kind: 'turn_finished';
      session_id: string;
      reply: string;
      duration_ms: number;
      prompt_tokens: number;
      completion_tokens: number;
      cached_tokens?: number;
      model_calls?: number;
    }
  | { kind: 'turn_failed'; session_id: string; error: string }
  | { kind: 'resync' }
  | { kind: 'reasoning_delta'; session_id: string; delta: string }
  | { kind: 'content_delta'; session_id: string; delta: string }
  | { kind: 'tool_executing'; session_id: string; name: string; arguments: unknown }
  | { kind: 'tool_output'; session_id: string; name: string; chunk: string }
  | { kind: 'tool_executed'; session_id: string; name: string; is_error: boolean; output: string }
  | { kind: 'context_tokens_updated'; session_id: string; tokens_used: number; reset: boolean }
  | { kind: 'compaction_started'; session_id: string; forced: boolean }
  | {
      kind: 'compaction_finished';
      session_id: string;
      turns?: number | null;
      messages?: number | null;
      summary?: string | null;
      error?: string | null;
    }
  | { kind: 'memory_saved'; session_id: string; name: string; detail?: string | null; status: string }
  | { kind: 'note_saved'; session_id: string; name: string; detail?: string | null; status: string }
  | { kind: 'memory_pass_started'; session_id: string; model: string }
  | { kind: 'memory_pass_finished'; session_id: string; memories: number; notes: number }
  | { kind: 'interrupted'; session_id: string; text: string; reasoning: string; partial: string }
  | { kind: 'steered'; session_id: string; text: string }
  | { kind: 'subagent_started'; session_id: string; id: string; goal: string }
  | { kind: 'subagent_progress'; session_id: string; id: string; activity: string }
  | { kind: 'subagent_finished'; session_id: string; id: string; success: boolean; summary: string }
  | {
      kind: 'job_completed';
      session_id: string;
      job_id: string;
      command: string;
      status: string;
      elapsed_secs: number;
    }
  | { kind: 'model_changed'; session_id: string; provider: string; model: string }
  | {
      kind: 'approval_requested';
      request_id: string;
      session_id: string;
      request: ApprovalRequestPayload;
    }
  | {
      kind: 'clarify_requested';
      request_id: string;
      session_id: string;
      request: ClarifyRequestPayload;
    }
  | { kind: 'sudo_requested'; request_id: string; session_id: string; command: string }
  | { kind: 'artifact_recorded'; session_id: string; artifact: ArtifactInfo };

export interface PluginBuilderSpec {
  name: string;
  description: string;
  author: string;
  version: string;
  tools: Array<{
    name: string;
    description: string;
    parameters_schema: unknown;
    handler_code: string;
  }>;
  agents: Array<{
    name: string;
    description: string;
    system_prompt: string;
    tools: string[];
    default_provider?: string;
    default_model?: string;
  }>;
  schedules: Array<{
    id: string;
    title: string;
    prompt: string;
    cron_expr?: string;
    interval_secs?: number;
  }>;
}

export interface TeamMember {
  name: string;
  role: string;
  job: string;
  provider?: string | null;
  model?: string | null;
  reasoning_effort: string;
  is_orchestrator: boolean;
}

export interface TeamManifest {
  name: string;
  team_dir: string;
  orchestrator: string;
  goal_summary: string;
  shared_memory: boolean;
  members: TeamMember[];
  created_at: string;
}

export interface TeamMemberState {
  name: string;
  role: string;
  job: string;
  status: string;
  provider?: string | null;
  model?: string | null;
  reasoning_effort: string;
  is_orchestrator: boolean;
  session_id: string;
  latest_tool_call?: string | null;
  latest_tool_result?: string | null;
  unread_count: number;
  updated_at: string;
}

export interface TeamMessage {
  id: string;
  ts: string;
  from: string;
  to: string;
  kind: string;
  body: string;
}

export interface TeamDetailPayload {
  team: TeamManifest;
  states: TeamMemberState[];
  messages: TeamMessage[];
  board: string;
}
