import React, { useEffect, useState } from 'react';
import {
  CheckCircle2,
  Copy,
  GitCompare,
  Play,
  RefreshCw,
  Terminal,
  X,
  XCircle,
} from 'lucide-react';
import { copyToClipboard, MarkdownContent } from './MarkdownContent';

interface ParsedJobBlock {
  id: string;
  status: string;
  exitCode: number | null;
  command: string;
  duration: string;
  tail: string;
}

const JOB_HEADER_RE = /\[background job finished\]/i;

function parseJobBlock(raw: string): ParsedJobBlock | null {
  const lines = raw.trim().split('\n');
  let id = 'job';
  let status = 'completed';
  let exitCode: number | null = null;
  let command = '';
  let duration = '';
  let tailStart = -1;

  for (let i = 0; i < lines.length; i++) {
    const ln = lines[i].trim();
    const idMatch = /Background job\s+(\S+)\s+stopped:\s*(.+)$/i.exec(ln);
    if (idMatch) {
      id = idMatch[1];
      status = idMatch[2];
      const ec = /exit\s+(-?\d+)/i.exec(status);
      if (ec) exitCode = Number(ec[1]);
      continue;
    }
    if (ln.toLowerCase().startsWith('command:')) {
      command = ln.slice('command:'.length).trim();
      continue;
    }
    if (ln.toLowerCase().startsWith('duration:')) {
      duration = ln.slice('duration:'.length).trim();
      continue;
    }
    if (ln.toLowerCase().startsWith('output tail:')) {
      tailStart = i + 1;
      break;
    }
  }

  if (!command && id === 'job') return null;
  const tail = tailStart >= 0 ? lines.slice(tailStart).join('\n').trim() : '';
  return { id, status, exitCode, command, duration, tail };
}

const JobResultCard: React.FC<{ job: ParsedJobBlock }> = ({ job }) => {
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const ok = job.exitCode === 0 || (job.exitCode === null && /completed/i.test(job.status));

  const handleCopyCmd = (e: React.MouseEvent) => {
    e.stopPropagation();
    copyToClipboard(job.command)
      .then(() => {
        setCopied(true);
        setTimeout(() => setCopied(false), 1400);
      })
      .catch(() => {});
  };

  return (
    <div className="job-result-card">
      <button type="button" className="job-result-header" onClick={() => setOpen((v) => !v)}>
        <div className="job-result-left">
          {ok ? (
            <CheckCircle2 size={14} style={{ color: 'var(--success)', flexShrink: 0 }} />
          ) : (
            <XCircle size={14} style={{ color: 'var(--danger)', flexShrink: 0 }} />
          )}
          <span className="job-result-id">{job.id}</span>
          <span className={`job-result-badge ${ok ? 'ok' : 'err'}`}>
            {job.exitCode !== null ? `EXIT ${job.exitCode}` : job.status.toUpperCase()}
          </span>
          {job.duration && <span className="job-result-meta">{job.duration}</span>}
        </div>
        <span className="job-result-meta">{open ? 'Hide' : 'Details'}</span>
      </button>
      {open && (
        <div className="job-result-body">
          {job.command && (
            <div className="job-result-cmd">
              <span>
                <Terminal size={12} style={{ verticalAlign: 'middle', marginRight: 6 }} />
                {job.command}
              </span>
              <button type="button" className="md-copy-btn" onClick={handleCopyCmd}>
                <Copy size={11} />
                <span>{copied ? 'Copied' : 'Copy'}</span>
              </button>
            </div>
          )}
          <pre className="job-result-tail">{job.tail || '(no output)'}</pre>
        </div>
      )}
    </div>
  );
};

/**
 * Renders assistant Markdown while upgrading raw `[background job finished]`
 * sections into structured, collapsible Job Cards with status pills and logs.
 */
export const StructuredAssistantContent: React.FC<{ content: string }> = ({ content }) => {
  if (!JOB_HEADER_RE.test(content)) {
    return <MarkdownContent content={content} />;
  }

  const segments: Array<{ kind: 'md'; text: string } | { kind: 'job'; job: ParsedJobBlock }> = [];
  const blocks = content.split(/(?=\[background job finished\])/i);

  for (const blk of blocks) {
    if (JOB_HEADER_RE.test(blk)) {
      // Split right after `(no output)` or first blank line following Output tail
      const tailEndMatch = /(Output tail:\s*\n(?:.*?\n?))(\n\n|$)/is.exec(blk);
      if (tailEndMatch) {
        const endIdx = tailEndMatch.index + tailEndMatch[0].length;
        const jobPart = blk.slice(0, endIdx);
        const rest = blk.slice(endIdx).trim();
        const parsed = parseJobBlock(jobPart);
        if (parsed) {
          segments.push({ kind: 'job', job: parsed });
          if (rest) segments.push({ kind: 'md', text: rest });
          continue;
        }
      }
      const parsed = parseJobBlock(blk);
      if (parsed) {
        segments.push({ kind: 'job', job: parsed });
        continue;
      }
    }
    if (blk.trim()) {
      segments.push({ kind: 'md', text: blk });
    }
  }

  return (
    <>
      {segments.map((seg, i) =>
        seg.kind === 'job' ? (
          <JobResultCard key={`job-${i}`} job={seg.job} />
        ) : (
          <MarkdownContent key={`md-${i}`} content={seg.text} />
        )
      )}
    </>
  );
};

// Re-export icons not used directly if needed in sibling components
export { GitCompare, Play, RefreshCw, X };
