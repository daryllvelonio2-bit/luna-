import React, { useState } from 'react';
import { ShieldAlert, KeyRound, Cpu, ListChecks, X } from 'lucide-react';
import { api } from '../api';
import { useModalA11y } from '../hooks/useModalA11y';

interface DecisionModelGateModalProps {
  isOpen: boolean;
  /** The held message, shown so the user sees what is waiting. */
  heldMessage: string;
  needsModel: boolean;
  needsInstructions: boolean;
  /** Active instruction count, so the popup can say "0 active". */
  instructionsActive: number;
  onClose: () => void;
  onPickModel: () => void;
  onCloseAndOpenConnect: () => void;
  onSaved: () => void;
}

/**
 * The `auto` setup gate.
 *
 * Shown when a message was held because the `auto` approval level has no decision model (or no
 * active priority instruction to enforce). Nothing is lost: the text sits in the popup, and the
 * parent auto-sends it the moment both halves are configured.
 */
export const DecisionModelGateModal: React.FC<DecisionModelGateModalProps> = ({
  isOpen,
  heldMessage,
  needsModel,
  needsInstructions,
  instructionsActive,
  onClose,
  onPickModel,
  onCloseAndOpenConnect,
  onSaved,
}) => {
  const [draft, setDraft] = useState('');
  const cardRef = useModalA11y<HTMLDivElement>(isOpen, onClose);

  if (!isOpen) return null;

  return (
    <div className="modal-backdrop">
      <div
        ref={cardRef}
        className="modal-card"
        role="dialog"
        aria-modal="true"
        aria-label="Auto mode needs a decision model"
        tabIndex={-1}
      >
        <div className="modal-header">
          <div className="modal-title-row">
            <ShieldAlert size={17} className="text-warning" />
            <span>Auto mode needs a decision model</span>
          </div>
          <button type="button" className="icon-btn" onClick={onClose} title="Cancel">
            <X size={15} />
          </button>
        </div>

        <div className="modal-body">
          <p className="setting-row-desc">
            In <strong>auto</strong>, Luna asks a decision model to judge every mutating call
            against your priority instructions. Your message is held until that is set up — it is
            not lost, and it sends as soon as both halves exist.
          </p>

          {heldMessage && (
            <div className="form-group">
              <span className="form-label">Held message</span>
              <div className="code-inline-block">{heldMessage}</div>
            </div>
          )}

          {needsModel && (
            <button
              type="button"
              className="setting-row setting-row-clickable"
              onClick={onPickModel}
            >
              <div className="setting-row-info">
                <div className="setting-row-label">
                  <Cpu size={13} /> I already have a decision model
                </div>
                <div className="setting-row-desc">
                  Pick the provider and model that judges calls (saved as the approval model).
                </div>
              </div>
            </button>
          )}

          {needsModel && (
            <button
              type="button"
              className="setting-row setting-row-clickable"
              onClick={onCloseAndOpenConnect}
            >
              <div className="setting-row-info">
                <div className="setting-row-label">
                  <KeyRound size={13} /> Connect a provider first
                </div>
                <div className="setting-row-desc">
                  Add an API key, then pick the decision model. Same as /connect.
                </div>
              </div>
            </button>
          )}

          {needsInstructions && (
            <div className="form-group">
              <span className="form-label">
                <ListChecks size={13} /> Priority instruction ({instructionsActive} active)
              </span>
              <div className="setting-row-desc">
                The decision model enforces these. Describe what must not happen — for example,
                deny local builds so work goes through GitHub Actions.
              </div>
              <input
                type="text"
                className="form-input"
                value={draft}
                placeholder='e.g. "Deny local builds — tests/builds must run on GitHub Actions"'
                onChange={(e) => setDraft(e.target.value)}
              />
              <button
                type="button"
                className="btn-primary"
                disabled={!draft.trim()}
                onClick={async () => {
                  await api.addInstruction(draft.trim());
                  setDraft('');
                  onSaved();
                }}
              >
                Save instruction
              </button>
            </div>
          )}
        </div>
      </div>
    </div>
  );
};