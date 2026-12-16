import React, { useEffect, useState } from 'react';
import { api } from '../api';
import type { TokenHarborUsagePayload } from '../types';

interface Props {
  provider: string;
  model?: string;
  onOpenUsage: () => void;
}

export const TokenHarborUsage: React.FC<Props> = ({ provider, model, onOpenUsage }) => {
  const [payload, setPayload] = useState<TokenHarborUsagePayload | null>(null);

  useEffect(() => {
    if (!provider || provider.toLowerCase() !== 'tokenharbor') return;
    let cancelled = false;
    const load = async () => {
      try {
        const res = await api.getTokenHarborUsage();
        if (!cancelled) setPayload(res);
      } catch {
        if (!cancelled) setPayload(null);
      }
    };
    void load();
    const t = window.setInterval(load, 60_000);
    return () => {
      cancelled = true;
      window.clearInterval(t);
    };
  }, [provider]);

  if (!provider || provider.toLowerCase() !== 'tokenharbor') return null;
  if (!payload || payload.provider !== 'tokenharbor') return null;
  if (!payload.accounts || payload.accounts.length === 0) return null;
  if (payload.error) return null;

  const usedPct =
    payload.primaryUsedPct ??
    (model && !model.toLowerCase().endsWith(':free') && payload.planUsedPct != null
      ? payload.planUsedPct
      : payload.freeUsedPct);
  const remaining = Math.max(0, Math.min(1, 1 - usedPct / 100));
  const color = remaining > 0.5 ? '#22c55e' : remaining > 0.2 ? '#f59e0b' : '#ef4444';
  const r = 9;
  const circumference = 2 * Math.PI * r;
  const resetLabel = payload.nextResetAt
    ? new Date(payload.nextResetAt).toLocaleDateString(undefined, {
        month: 'short',
        day: 'numeric',
      })
    : null;

  return (
    <button
      type="button"
      className="composer-ghost-pill tokenharbor-usage-pill tabular-nums"
      onClick={onOpenUsage}
      title={`TokenHarbor pooled allowance: ${Math.round(usedPct)}% used, ${payload.availableCount}/${payload.distinctKeys} accounts available${resetLabel ? `, next reset ${resetLabel}` : ''}`}
    >
      <svg width="22" height="22" viewBox="0 0 24 24" aria-hidden="true">
        <circle cx="12" cy="12" r={r} fill="none" stroke="currentColor" strokeOpacity="0.25" strokeWidth="2.5" />
        <circle
          cx="12"
          cy="12"
          r={r}
          fill="none"
          stroke={color}
          strokeWidth="2.5"
          strokeLinecap="round"
          strokeDasharray={`${remaining * circumference} ${circumference}`}
          transform="rotate(-90 12 12)"
        />
      </svg>
      <span>
        {Math.round(usedPct)}% used · {payload.availableCount}/{payload.distinctKeys} accts
        {resetLabel ? ` · resets ${resetLabel}` : ''}
      </span>
    </button>
  );
};
