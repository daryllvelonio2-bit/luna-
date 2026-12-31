import React, { useState, useEffect, useMemo, useRef, useCallback, useDeferredValue } from 'react';
import type {
  AccountInfo,
  ModelScope,
  ModelTarget,
  ProviderInfo,
  RotationStrategy,
} from '../types';
import { api } from '../api';
import { compareProvidersMostUsed, isProviderConfigured, providerUsage } from '../types';
import {
  Search,
  Check,
  RefreshCw,
  Plus,
  X,
  ChevronLeft,
  ChevronRight,
  Trash2,
  RotateCcw,
} from 'lucide-react';
import { useModalA11y } from '../hooks/useModalA11y';
import { useIsNarrowViewport } from '../hooks/useMediaQuery';

interface ModelPickerModalProps {
  isOpen: boolean;
  onClose: () => void;
  anchorRect?: DOMRect | null;
  providers: ProviderInfo[];
  activeProvider: string;
  activeModel: string;
  sessionId: string | null;
  initialTarget?: ModelTarget;
  initialScope?: ModelScope;
  onSelectModel: (
    provider: string,
    model: string,
    scope: ModelScope,
    target: ModelTarget
  ) => Promise<void>;
  onRefreshProvider: (
    providerId: string,
    credentialId?: string,
    force?: boolean
  ) => Promise<string[]>;
  onSaveCredential: (provider: string, key: string, label?: string) => Promise<void>;
  onRemoveCredential: (provider: string, credId: string) => Promise<void>;
  onSetPriorityAccount: (
    provider: string,
    credId: string,
    scope: ModelScope
  ) => Promise<void>;
  onSetRotationStrategy: (provider: string, strategy: RotationStrategy) => Promise<void>;
  onResetCooldowns: (provider: string) => Promise<void>;
  onAddCustomProvider: (payload: {
    id: string;
    base_url: string;
    api_key?: string;
    label?: string;
  }) => Promise<void>;
  /** Delete a stale custom provider (config + pool). Optional for callers that
   * don't need the control; when present, custom rows get a remove button. */
  onRemoveCustomProvider?: (providerId: string) => Promise<void>;
}

type PickerStep = 'provider' | 'account' | 'model';

/** Rows rendered at a time in the model list. Some providers publish 1,000+
 * models; rendering them all as DOM buttons froze the picker. The list grows
 * in pages as the user scrolls (or via the footer button). */
const MODEL_PAGE_SIZE = 60;

const ModelRow = React.memo(
  ({
    name,
    isActive,
    disabled,
    onChoose,
  }: {
    name: string;
    isActive: boolean;
    disabled: boolean;
    onChoose: (modelId: string) => void;
  }) => (
    <button
      type="button"
      className={`popover-row ${isActive ? 'active' : ''}`}
      disabled={disabled}
      onClick={() => onChoose(name)}
    >
      <span className="popover-model-name">{name}</span>
      {isActive && <Check size={13} className="text-accent" />}
    </button>
  )
);
ModelRow.displayName = 'ModelRow';

const TARGET_LABEL: Record<ModelTarget, string> = {
  session: 'Session',
  default: 'Default',
  compact: 'Compact',
  bgsaver: 'Memory saver',
  approval: 'Approval',
};

const STRATEGIES: Array<{ value: RotationStrategy; label: string }> = [
  { value: 'round_robin', label: 'Round robin' },
  { value: 'fill_first', label: 'Fill first' },
  { value: 'least_used', label: 'Least used' },
  { value: 'random', label: 'Random' },
  { value: 'never', label: 'Priority only' },
];

export const ModelPickerModal: React.FC<ModelPickerModalProps> = ({
  isOpen,
  onClose,
  anchorRect,
  providers,
  activeProvider,
  activeModel,
  sessionId,
  initialTarget = 'session',
  initialScope = 'session',
  onSelectModel,
  onRefreshProvider,
  onSaveCredential,
  onRemoveCredential,
  onSetPriorityAccount,
  onSetRotationStrategy,
  onResetCooldowns,
  onAddCustomProvider,
  onRemoveCustomProvider,
}) => {
  const [step, setStep] = useState<PickerStep>('provider');
  const [query, setQuery] = useState('');
  const [selectedProvider, setSelectedProvider] = useState(activeProvider);
  const [selectedAccountId, setSelectedAccountId] = useState<string | null>(null);
  const [accountModels, setAccountModels] = useState<string[] | null>(null);
  const [loadingModels, setLoadingModels] = useState(false);
  const [visibleModelCount, setVisibleModelCount] = useState(MODEL_PAGE_SIZE);
  /** Monotonic token: only the latest background model load may publish. */
  const loadSeqRef = useRef(0);
  const modelListRef = useRef<HTMLDivElement>(null);

  const [scope, setScope] = useState<ModelScope>(initialScope);
  const [target, setTarget] = useState<ModelTarget>(initialTarget);
  const [saving, setSaving] = useState(false);

  const [showAddAccount, setShowAddAccount] = useState(false);
  const [accLabel, setAccLabel] = useState('');
  const [accKey, setAccKey] = useState('');

  const [showCustomProvider, setShowCustomProvider] = useState(false);
  const [customProvId, setCustomProvId] = useState('');
  const [customProvUrl, setCustomProvUrl] = useState('');
  const [customProvKey, setCustomProvKey] = useState('');

  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);

  const cardRef = useModalA11y<HTMLDivElement>(isOpen, onClose);

  // Resize guard (item 88): an anchored popover positioned from a stale
  // anchor rect drifts off-screen after a resize/rotation. Close it when
  // the viewport crosses into the narrow band; CSS renders a sheet there.
  const isNarrowNow = useIsNarrowViewport();
  const narrowRef = useRef(isNarrowNow);
  narrowRef.current = isNarrowNow;
  useEffect(() => {
    if (!isOpen) return;
    const onResize = () => {
      if (narrowRef.current) onClose();
    };
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, [isOpen, onClose]);

  useEffect(() => {
    if (!isOpen) return;
    const initialProvId = activeProvider || providers[0]?.id || '';
    const initialProv = providers.find((p) => p.id === initialProvId);
    const hasQuickModels = Boolean(
      initialProv && (initialProv.configured || initialProv.models.length > 0)
    );
    setStep(hasQuickModels ? 'model' : 'provider');
    setQuery('');
    setSelectedProvider(initialProvId);
    const activeAcc = initialProv ? activeAccountForProvider(initialProv.accounts) : undefined;
    setSelectedAccountId(activeAcc?.id || (initialProv?.accounts.length === 1 ? initialProv.accounts[0].id : null));
    setAccountModels(null);
    setLoadingModels(false);
    setVisibleModelCount(MODEL_PAGE_SIZE);
    loadSeqRef.current += 1;
    setTarget(initialTarget);
    setScope(
      initialTarget === 'default' || initialTarget === 'bgsaver' || initialTarget === 'approval'
        ? 'global'
        : sessionId
        ? initialScope
        : 'global'
    );
    setShowAddAccount(false);
    setShowCustomProvider(false);
    setAccLabel('');
    setAccKey('');
    setErrorMsg(null);
    setTimeout(() => searchRef.current?.focus(), 20);
  }, [isOpen, activeProvider, initialTarget, initialScope, sessionId]);

  const sortedProviders = useMemo(() => {
    // Only providers the user can actually use: installed CLIs or configured API providers.
    return providers
      .filter(isProviderConfigured)
      .sort((a, b) => compareProvidersMostUsed(a, b, activeProvider));
  }, [providers, activeProvider]);

  const currentProviderObj = useMemo(
    () => providers.find((p) => p.id === selectedProvider) || sortedProviders[0],
    [providers, selectedProvider, sortedProviders]
  );

  // The text field updates urgently with every keystroke; the (potentially
  // thousand-entry) filtering follows at deferred priority so typing never
  // waits on the list render.
  const deferredQuery = useDeferredValue(query);
  const normalizedQuery = deferredQuery.trim().toLowerCase();

  const filteredProviders = useMemo(() => {
    if (!normalizedQuery) return sortedProviders;
    return sortedProviders.filter(
      (p) =>
        p.display_name.toLowerCase().includes(normalizedQuery) ||
        p.id.toLowerCase().includes(normalizedQuery) ||
        (p.protocol_label || '').toLowerCase().includes(normalizedQuery)
    );
  }, [sortedProviders, normalizedQuery]);

  const cliProviders = useMemo(
    () => filteredProviders.filter((p) => p.is_cli),
    [filteredProviders]
  );
  const apiProviders = useMemo(
    () => filteredProviders.filter((p) => !p.is_cli),
    [filteredProviders]
  );

  const rawModelsForStep = useMemo(() => {
    if (accountModels !== null) return accountModels;
    return currentProviderObj?.models || [];
  }, [accountModels, currentProviderObj]);

  const filteredModels = useMemo(() => {
    if (!normalizedQuery) return rawModelsForStep;
    return rawModelsForStep.filter((m) => m.toLowerCase().includes(normalizedQuery));
  }, [rawModelsForStep, normalizedQuery]);

  const visibleModels = useMemo(
    () => filteredModels.slice(0, visibleModelCount),
    [filteredModels, visibleModelCount]
  );
  const hasMoreModels = visibleModelCount < filteredModels.length;

  // Start each new list from the first page (provider/account/step or a
  // settled search change), never mid-scroll in the previous list.
  useEffect(() => {
    setVisibleModelCount(MODEL_PAGE_SIZE);
  }, [selectedProvider, selectedAccountId, step, normalizedQuery]);

  const showMoreModels = useCallback(() => {
    setVisibleModelCount((c) => c + MODEL_PAGE_SIZE);
  }, []);

  const handleModelListScroll = useCallback(() => {
    const el = modelListRef.current;
    if (!el) return;
    const nearBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 90;
    if (nearBottom) {
      setVisibleModelCount((c) => c + MODEL_PAGE_SIZE);
    }
  }, []);

  const isGlobalOnlyTarget =
    target === 'default' || target === 'bgsaver' || target === 'approval';
  const effectiveScope: ModelScope = isGlobalOnlyTarget || !sessionId ? 'global' : scope;

  const activeAccountForProvider = (accounts: AccountInfo[]): AccountInfo | undefined => {
    if (effectiveScope === 'session') {
      return accounts.find((a) => a.is_session_priority) || accounts.find((a) => a.is_priority);
    }
    return accounts.find((a) => a.is_priority);
  };

  const accounts = currentProviderObj?.accounts || [];
  const prioritizedAcc = activeAccountForProvider(accounts);
  const selectedAccount = accounts.find((a) => a.id === selectedAccountId) || null;
  const hasCooldowns = accounts.some((a) => a.is_temporarily_disabled);

  const loadModelsForAccount = async (
    providerId: string,
    credentialId: string | null,
    force: boolean
  ) => {
    const seq = ++loadSeqRef.current;
    const isCurrent = () => loadSeqRef.current === seq;
    setLoadingModels(true);
    setErrorMsg(null);
    try {
      const models = await onRefreshProvider(providerId, credentialId || undefined, force);
      if (isCurrent()) setAccountModels(models);
    } catch (e) {
      if (isCurrent()) {
        setAccountModels(null);
        setErrorMsg(`Could not refresh account models: ${String(e)}`);
      }
    } finally {
      if (isCurrent()) setLoadingModels(false);
    }
  };

  const handleSelectProvider = (providerId: string) => {
    loadSeqRef.current += 1;
    setLoadingModels(false);
    setSelectedProvider(providerId);
    const prov = providers.find((p) => p.id === providerId);
    const accs = prov?.accounts || [];
    setAccountModels(null);
    setShowAddAccount(false);
    setShowCustomProvider(false);
    setErrorMsg(null);
    setQuery('');
    if (prov?.is_cli) {
      void api.warmProvider(providerId, undefined, sessionId).catch(() => {});
      setSelectedAccountId(null);
      setStep('model');
    } else if (accs.length <= 1) {
      setSelectedAccountId(accs.length === 1 ? accs[0].id : null);
      setStep('model');
    } else {
      setSelectedAccountId(null);
      setStep('account');
    }
    setTimeout(() => searchRef.current?.focus(), 20);
  };

  // Go to the model step immediately with the already-known (cached) models,
  // and run the priority write + per-account refresh in the background. The
  // old flow awaited both network calls before switching steps, so a slow
  // provider endpoint left the picker looking frozen on the account step.
  const handleSelectAccount = (acc: AccountInfo) => {
    if (!currentProviderObj) return;
    const providerId = currentProviderObj.id;
    const scope = effectiveScope;
    setSelectedAccountId(acc.id);
    setAccountModels(null);
    setQuery('');
    setStep('model');
    setErrorMsg(null);
    setTimeout(() => searchRef.current?.focus(), 20);
    void (async () => {
      try {
        await onSetPriorityAccount(providerId, acc.id, scope);
      } catch (e) {
        setErrorMsg(String(e));
        return;
      }
      await loadModelsForAccount(providerId, acc.id, false);
    })();
  };

  const handleSkipAccount = async () => {
    if (!currentProviderObj) return;
    setSelectedAccountId(null);
    setAccountModels(null);
    setQuery('');
    setStep('model');
    setTimeout(() => searchRef.current?.focus(), 20);
  };

  const currentProviderId = currentProviderObj?.id;
  const handleChooseModel = useCallback(
    (modelId: string) => {
      if (!currentProviderId || !modelId.trim()) return;
      const chosen = modelId.trim();
      onClose();
      void onSelectModel(currentProviderId, chosen, effectiveScope, target).catch((e) => {
        console.error('Failed to set model:', e);
      });
    },
    [currentProviderId, effectiveScope, target, onSelectModel, onClose]
  );

  const handleSaveAccount = async () => {
    if (!currentProviderObj || !accKey.trim()) return;
    setSaving(true);
    setErrorMsg(null);
    try {
      await onSaveCredential(
        currentProviderObj.id,
        accKey.trim(),
        accLabel.trim() || undefined
      );
      setAccLabel('');
      setAccKey('');
      setShowAddAccount(false);
    } catch (e) {
      setErrorMsg(`Failed to add account: ${String(e)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleCreateCustomProvider = async () => {
    if (!customProvId.trim() || !customProvUrl.trim()) return;
    setSaving(true);
    setErrorMsg(null);
    try {
      const nextId = customProvId.trim().toLowerCase();
      await onAddCustomProvider({
        id: customProvId.trim(),
        base_url: customProvUrl.trim(),
        api_key: customProvKey.trim() || undefined,
      });
      setSelectedProvider(nextId);
      setCustomProvId('');
      setCustomProvUrl('');
      setCustomProvKey('');
      setShowCustomProvider(false);
      setStep('account');
    } catch (e) {
      setErrorMsg(`Failed to add provider: ${String(e)}`);
    } finally {
      setSaving(false);
    }
  };

  if (!isOpen) return null;

  const popoverStyle: React.CSSProperties | undefined = anchorRect
    ? (() => {
        const width = 360;
        const left = Math.max(
          12,
          Math.min(anchorRect.left, (typeof window !== 'undefined' ? window.innerWidth : 1024) - width - 12)
        );
        const bottom = Math.max(
          12,
          (typeof window !== 'undefined' ? window.innerHeight : 768) - anchorRect.top + 8
        );
        return {
          position: 'fixed',
          left: `${left}px`,
          bottom: `${bottom}px`,
          width: `${width}px`,
          maxHeight: `min(400px, calc(100vh - ${bottom + 16}px))`,
        };
      })()
    : undefined;

  const content = (
    <div
      ref={cardRef}
      className={`model-popover ${anchorRect ? '' : 'model-popover-centered'}`}
      style={popoverStyle}
      role="dialog"
      aria-modal="true"
      tabIndex={-1}
      aria-label="Select provider, account, and model"
      onClick={(e) => e.stopPropagation()}
    >
      {/* Compact Header / Breadcrumb */}
      <div className="model-popover-head">
        <div className="model-popover-title">
          {step !== 'provider' && (
            <button
              type="button"
              className="popover-back-btn"
              onClick={() => {
                loadSeqRef.current += 1;
                setLoadingModels(false);
                setQuery('');
                setErrorMsg(null);
                setShowCustomProvider(false);
                setStep(
                  step === 'model'
                    ? (currentProviderObj?.accounts.length ?? 0) > 1
                      ? 'account'
                      : 'provider'
                    : 'provider'
                );
              }}
              title="Back"
            >
              <ChevronLeft size={14} />
            </button>
          )}
          <span className="model-popover-heading">
            {step === 'provider'
              ? 'Provider'
              : step === 'account'
              ? `${currentProviderObj?.display_name || 'Provider'} · Account`
              : `${currentProviderObj?.display_name || 'Models'}${
                  selectedAccount ? ` · ${selectedAccount.label}` : ''
                }`}
          </span>
          {target !== 'session' && (
            <span className="popover-target-badge">{TARGET_LABEL[target]}</span>
          )}
        </div>

        <div className="model-popover-head-right">
          {!isGlobalOnlyTarget && sessionId && (
            <div className="segmented-toggle segmented-toggle-xs" role="group" aria-label="Scope">
              <button
                type="button"
                className={`segmented-btn ${effectiveScope === 'session' ? 'active' : ''}`}
                onClick={() => setScope('session')}
                title="Apply to this session only"
              >
                Session
              </button>
              <button
                type="button"
                className={`segmented-btn ${effectiveScope === 'global' ? 'active' : ''}`}
                onClick={() => setScope('global')}
                title="Save as global default"
              >
                Global
              </button>
            </div>
          )}
          <button type="button" className="icon-btn" onClick={onClose} aria-label="Close">
            <X size={14} />
          </button>
        </div>
      </div>

      {errorMsg && <div className="popover-error">{errorMsg}</div>}

      {/* Step 1: Provider Picker */}
      {step === 'provider' && (
        <>
          <div className="popover-search-row">
            <Search size={13} className="picker-search-icon" />
            <input
              ref={searchRef}
              type="text"
              className="popover-search-input"
              placeholder="Filter providers…"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
            <button
              type="button"
              className="picker-mini-btn"
              onClick={() => setShowCustomProvider((v) => !v)}
              title="Add custom OpenAI-compatible provider"
            >
              <Plus size={11} />
              <span>Custom</span>
            </button>
          </div>

          {showCustomProvider ? (
            <div className="popover-form-body">
              <input
                type="text"
                className="form-input"
                placeholder="Provider id (e.g. vllm, lmstudio)"
                value={customProvId}
                onChange={(e) => setCustomProvId(e.target.value)}
              />
              <input
                type="text"
                className="form-input"
                placeholder="Base URL (e.g. http://localhost:8000/v1)"
                value={customProvUrl}
                onChange={(e) => setCustomProvUrl(e.target.value)}
              />
              <input
                type="password"
                className="form-input"
                placeholder="API key (optional)"
                value={customProvKey}
                onChange={(e) => setCustomProvKey(e.target.value)}
              />
              <div className="inline-row">
                <button
                  type="button"
                  className="btn btn-secondary btn-xs"
                  onClick={() => setShowCustomProvider(false)}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  className="btn btn-primary btn-xs"
                  disabled={saving || !customProvId.trim() || !customProvUrl.trim()}
                  onClick={handleCreateCustomProvider}
                >
                  Save
                </button>
              </div>
            </div>
          ) : (
            <div className="popover-list">
              {filteredProviders.length === 0 ? (
                <div className="popover-empty-block text-muted">
                  No configured providers yet. Add a key for a provider, install a local CLI (agy / claude / codex), or use Custom to add an endpoint.
                </div>
              ) : (
                <>
                  {cliProviders.length > 0 && (
                    <>
                      <div className="popover-section-label">Local CLIs</div>
                      {cliProviders.map((p) => {
                        const isActive = p.id === activeProvider;
                        const statusText = p.cli_status || 'Detected';
                        const isWarm = statusText === 'Warm';
                        return (
                          <div key={p.id} className={`popover-row-wrap ${isActive ? 'active' : ''}`}>
                            <button
                              type="button"
                              className="popover-row-btn"
                              onClick={() => handleSelectProvider(p.id)}
                            >
                              <span className="picker-provider-left">
                                <span
                                  className={`picker-status-dot ${isWarm ? 'configured' : 'cli'}`}
                                />
                                <span className="picker-provider-meta">
                                  <span className="picker-provider-name">{p.display_name}</span>
                                  {p.protocol_label && (
                                    <span className="picker-provider-sub">{p.protocol_label}</span>
                                  )}
                                </span>
                              </span>
                              <span className="popover-row-right">
                                <span className={`cli-status-pill ${isWarm ? 'warm' : ''}`}>
                                  {statusText}
                                </span>
                                <span className="picker-count">{p.models.length}m</span>
                                <ChevronRight size={13} className="text-muted" />
                              </span>
                            </button>
                          </div>
                        );
                      })}
                    </>
                  )}
                  {apiProviders.length > 0 && (
                    <>
                      {cliProviders.length > 0 && (
                        <div className="popover-section-label">API Providers</div>
                      )}
                      {apiProviders.map((p) => {
                        const isActive = p.id === activeProvider;
                        const used = providerUsage(p).used;
                        return (
                          <div key={p.id} className={`popover-row-wrap ${isActive ? 'active' : ''}`}>
                            <button
                              type="button"
                              className="popover-row-btn"
                              onClick={() => handleSelectProvider(p.id)}
                            >
                              <span className="picker-provider-left">
                                <span className="picker-status-dot configured" />
                                <span className="picker-provider-name">{p.display_name}</span>
                              </span>
                              <span className="popover-row-right">
                                {used > 0 && <span className="picker-count">{used}×</span>}
                                <span className="picker-count">
                                  {p.accounts.length > 0 ? `${p.accounts.length}a` : `${p.models.length}m`}
                                </span>
                                <ChevronRight size={13} className="text-muted" />
                              </span>
                            </button>
                            {p.is_custom && onRemoveCustomProvider && (
                              <button
                                type="button"
                                className="popover-del-btn"
                                title={`Remove custom provider ${p.display_name}`}
                                aria-label={`Remove custom provider ${p.display_name}`}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  if (window.confirm(`Remove custom provider "${p.display_name}"? This deletes its config and saved keys.`)) {
                                    void onRemoveCustomProvider(p.id).catch((err) => setErrorMsg(String(err)));
                                  }
                                }}
                              >
                                <Trash2 size={12} />
                              </button>
                            )}
                          </div>
                        );
                      })}
                    </>
                  )}
                </>
              )}
            </div>
          )}
        </>
      )}

      {/* Step 2: Account Picker */}
      {step === 'account' && currentProviderObj && (
        <>
          <div className="popover-subbar">
            <div className="inline-row">
              {accounts.length > 1 && (
                <select
                  className="picker-inline-select"
                  value={currentProviderObj.rotation_strategy || 'round_robin'}
                  onChange={(e) =>
                    onSetRotationStrategy(
                      currentProviderObj.id,
                      e.target.value as RotationStrategy
                    )
                  }
                  title="Credential rotation strategy"
                >
                  {STRATEGIES.map((s) => (
                    <option key={s.value} value={s.value}>
                      {s.label}
                    </option>
                  ))}
                </select>
              )}
              {hasCooldowns && (
                <button
                  type="button"
                  className="picker-mini-btn"
                  onClick={() => onResetCooldowns(currentProviderObj.id)}
                  title="Reset cooldowns"
                >
                  <RotateCcw size={11} />
                  <span>Reset</span>
                </button>
              )}
            </div>
            <button
              type="button"
              className="picker-mini-btn"
              onClick={() => setShowAddAccount((v) => !v)}
            >
              <Plus size={11} />
              <span>Add key</span>
            </button>
          </div>

          {(showAddAccount || accounts.length === 0) && (
            <div className="popover-form-inline">
              <input
                type="text"
                className="form-input"
                placeholder="Label (e.g. work)"
                value={accLabel}
                onChange={(e) => setAccLabel(e.target.value)}
              />
              <input
                type="password"
                className="form-input"
                placeholder={`API key for ${currentProviderObj.display_name}…`}
                value={accKey}
                onChange={(e) => setAccKey(e.target.value)}
                onKeyDown={(e) => e.key === 'Enter' && handleSaveAccount()}
              />
              <button
                type="button"
                className="btn btn-primary btn-xs"
                onClick={handleSaveAccount}
                disabled={saving || !accKey.trim()}
              >
                Add
              </button>
            </div>
          )}

          <div className="popover-list">
            {accounts.length === 0 ? (
              <div className="popover-empty-block">
                <div className="text-muted">No accounts saved for {currentProviderObj.display_name}.</div>
                {currentProviderObj.models.length > 0 && (
                  <button
                    type="button"
                    className="btn btn-secondary btn-xs"
                    onClick={handleSkipAccount}
                  >
                    <span>Browse {currentProviderObj.models.length} models</span>
                    <ChevronRight size={12} />
                  </button>
                )}
              </div>
            ) : (
              accounts.map((acc) => {
                const isSelected = prioritizedAcc?.id === acc.id;
                return (
                  <div key={acc.id} className={`popover-row-wrap ${isSelected ? 'active' : ''}`}>
                    <button
                      type="button"
                      className="popover-row-btn"
                      onClick={() => handleSelectAccount(acc)}
                      disabled={saving}
                    >
                      <span className="picker-provider-left">
                        <span
                          className={`picker-status-dot ${
                            acc.is_temporarily_disabled ? '' : 'configured'
                          }`}
                        />
                        <span className="picker-provider-name">{acc.label}</span>
                      </span>
                      <span className="popover-row-right">
                        <span className="picker-count">
                          {acc.is_temporarily_disabled ? 'cooldown' : `${acc.usage_count}×`}
                        </span>
                        {isSelected && <Check size={12} className="text-accent" />}
                        <ChevronRight size={13} className="text-muted" />
                      </span>
                    </button>
                    <button
                      type="button"
                      className="popover-del-btn"
                      title="Remove account"
                      onClick={() => onRemoveCredential(currentProviderObj.id, acc.id)}
                    >
                      <Trash2 size={12} />
                    </button>
                  </div>
                );
              })
            )}
          </div>
        </>
      )}

      {/* Step 3: Models available for that account */}
      {step === 'model' && currentProviderObj && (
        <>
          <div className="popover-search-row">
            <Search size={13} className="picker-search-icon" />
            <input
              ref={searchRef}
              type="text"
              className="popover-search-input"
              placeholder="Filter models…"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
            <button
              type="button"
              className="picker-mini-btn"
              onClick={() =>
                loadModelsForAccount(currentProviderObj.id, selectedAccountId, true)
              }
              disabled={loadingModels}
              title="Refresh models for this account"
            >
              <RefreshCw size={11} className={loadingModels ? 'spin' : ''} />
              <span>{loadingModels ? 'Loading' : 'Refresh'}</span>
            </button>
          </div>

          <div
            className="popover-list"
            ref={modelListRef}
            onScroll={handleModelListScroll}
          >
            {loadingModels && filteredModels.length === 0 ? (
              <div className="popover-empty-block text-muted">
                Loading models for {selectedAccount?.label || currentProviderObj.display_name}…
              </div>
            ) : filteredModels.length === 0 ? (
              <div className="popover-empty-block text-muted">
                {normalizedQuery
                  ? `No models matching "${query.trim()}"`
                  : 'No models returned for this account.'}
              </div>
            ) : (
              visibleModels.map((m) => (
                <ModelRow
                  key={m}
                  name={m}
                  isActive={currentProviderObj.id === activeProvider && m === activeModel}
                  disabled={saving}
                  onChoose={handleChooseModel}
                />
              ))
            )}

            {hasMoreModels && (
              <button
                type="button"
                className="popover-row popover-row-more"
                onClick={showMoreModels}
              >
                <span>Show more models</span>
                <span className="picker-count tabular-nums">
                  {visibleModels.length} / {filteredModels.length}
                </span>
              </button>
            )}

            {normalizedQuery && !filteredModels.includes(query.trim()) && (
              <button
                type="button"
                className="popover-row popover-row-custom"
                disabled={saving}
                onClick={() => handleChooseModel(query.trim())}
              >
                <span className="popover-model-name">Use "{query.trim()}"</span>
              </button>
            )}
          </div>
        </>
      )}
    </div>
  );

  if (anchorRect) {
    return (
      <div className="popover-backdrop" onClick={onClose}>
        {content}
      </div>
    );
  }

  return (
    <div className="modal-backdrop" onClick={onClose}>
      {content}
    </div>
  );
};
