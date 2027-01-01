import React from 'react';
import { ShieldAlert, KeyRound, Cpu, X } from 'lucide-react';
import { useModalA11y } from '../hooks/useModalA11y';

interface DecisionModelGateModalProps {
  isOpen: boolean;
  /** The held message, shown so the user sees what is waiting. */
  heldMessage: string;
  needsModel: boolean;
  onClose: () => void;
  onPickModel: () => void;
  onCloseAndOpenConnect: () => void;
}

/**
 * The `auto` setup gate.
 *
 * Shown when a message was held because the `auto` approval level has no decision model.
 * Nothing is lost: the text sits in the popup, and the parent auto-sends it once configured.
 */
export const DecisionModelGateModal: React.FC<DecisionModelGateModalProps> = ({
  isOpen,
  heldMessage,
  needsModel,
  onClose,
  onPickModel,
  onCloseAndOpenConnect,
}) => {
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
            In <strong>auto</strong>, Luna asks a decision model to judge every mutating call.
            Your message is held until a decision model is configured — it is not lost, and it
            sends as soon as one is picked.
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
                  Add an API key, then pick the decision model.
                </div>
              </div>
            </button>
          )}
        </div>
      </div>
    </div>
  );
};