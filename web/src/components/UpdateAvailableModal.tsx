import React, { useState } from 'react';
import { ArrowUpCircle, ChevronDown, ChevronRight, X } from 'lucide-react';
import { MarkdownContent } from './MarkdownContent';
import { useModalA11y } from '../hooks/useModalA11y';
import type { UpdateCheckResponse } from '../types';

interface UpdateAvailableModalProps {
  isOpen: boolean;
  update: UpdateCheckResponse | null;
  installing: boolean;
  onUpdateNow: () => void;
  onUpdateLater: () => void;
}

/**
 * Launch-time "update available" popup, in the app's modal design language:
 * `modal-backdrop` + `modal-card`, same header/footer rhythm as Settings.
 * Collapsed by default; "View details" expands the release notes inline.
 */
export const UpdateAvailableModal: React.FC<UpdateAvailableModalProps> = ({
  isOpen,
  update,
  installing,
  onUpdateNow,
  onUpdateLater,
}) => {
  const [expanded, setExpanded] = useState(false);
  const cardRef = useModalA11y<HTMLDivElement>(isOpen, onUpdateLater);

  if (!isOpen || !update || !update.has_update) return null;

  const notes = (update.release_notes || '').trim();
  const hasNotes = notes.length > 0;

  return (
    <div className="modal-backdrop" onClick={onUpdateLater}>
      <div
        ref={cardRef}
        className="modal-card update-modal-card"
        role="dialog"
        aria-modal="true"
        aria-label="Update available"
        tabIndex={-1}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-header">
          <div className="modal-title-group">
            <ArrowUpCircle size={16} className="text-accent" />
            <span className="modal-title">Update available</span>
          </div>
          <button type="button" className="icon-btn" onClick={onUpdateLater} aria-label="Close">
            <X size={16} />
          </button>
        </div>

        <div className="modal-body">
          <div className="update-summary">
            <div className="update-summary-lead">A newer version of Luna is available</div>
            <div className="update-summary-versions tabular-nums">
              <span>{update.current_version}</span>
              <span aria-hidden="true">→</span>
              <span className="text-accent">{update.latest_version}</span>
            </div>
          </div>

          {hasNotes && (
            <div className="update-details">
              <button
                type="button"
                className="update-details-toggle"
                onClick={() => setExpanded((v) => !v)}
                aria-expanded={expanded}
              >
                {expanded ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
                <span>{expanded ? 'Hide details' : 'View details'}</span>
              </button>
              {expanded && (
                <div className="update-details-body md-prose">
                  <MarkdownContent content={notes} />
                </div>
              )}
            </div>
          )}

          {update.release_url && (
            <div className="update-release-link">
              <a href={update.release_url} target="_blank" rel="noreferrer">
                View release on GitHub
              </a>
            </div>
          )}
        </div>

        <div className="modal-footer">
          <button
            type="button"
            className="btn btn-secondary"
            onClick={onUpdateLater}
            disabled={installing}
          >
            Update later
          </button>
          <button
            type="button"
            className="btn btn-primary"
            onClick={onUpdateNow}
            disabled={installing}
          >
            <ArrowUpCircle size={14} />
            <span>{installing ? 'Updating…' : 'Update now'}</span>
          </button>
        </div>
      </div>
    </div>
  );
};
