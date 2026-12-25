import React, { useMemo, useState } from 'react';
import {
  Check,
  Copy,
  WrapText,
  ChevronDown,
  ChevronUp,
  Eye,
  Code2,
  Hash,
  Table2,
} from 'lucide-react';

interface MarkdownContentProps {
  content: string;
}

export function copyToClipboard(text: string): Promise<void> {
  if (navigator.clipboard && typeof navigator.clipboard.writeText === 'function') {
    return navigator.clipboard.writeText(text).catch(() => fallbackCopy(text));
  }
  return fallbackCopy(text);
}

function fallbackCopy(text: string): Promise<void> {
  return new Promise((resolve, reject) => {
    try {
      const textarea = document.createElement('textarea');
      textarea.value = text;
      textarea.style.position = 'fixed';
      textarea.style.left = '-9999px';
      textarea.style.top = '-9999px';
      document.body.appendChild(textarea);
      textarea.focus();
      textarea.select();
      const successful = document.execCommand('copy');
      document.body.removeChild(textarea);
      if (successful) resolve();
      else reject(new Error('execCommand copy failed'));
    } catch (e) {
      reject(e);
    }
  });
}

// ---------------------------------------------------------------------------
// Lightweight Zero-Bloat Syntax Highlighter
// ---------------------------------------------------------------------------

const COMMON_KEYWORDS = new Set([
  'async', 'await', 'break', 'case', 'catch', 'class', 'const', 'continue',
  'crate', 'def', 'default', 'delete', 'do', 'elif', 'else', 'enum', 'except',
  'export', 'extends', 'false', 'finally', 'fn', 'for', 'from', 'fun', 'func',
  'function', 'go', 'if', 'impl', 'import', 'in', 'interface', 'is', 'let',
  'loop', 'match', 'mod', 'move', 'mut', 'new', 'nil', 'None', 'null', 'or',
  'and', 'not', 'package', 'pass', 'private', 'pub', 'public', 'raise', 'ref',
  'return', 'self', 'Self', 'Some', 'static', 'struct', 'super', 'switch',
  'this', 'throw', 'trait', 'true', 'True', 'False', 'try', 'type', 'typeof',
  'undefined', 'unsafe', 'use', 'val', 'var', 'void', 'where', 'while', 'with',
  'yield', 'SELECT', 'FROM', 'WHERE', 'INSERT', 'UPDATE', 'DELETE', 'JOIN',
  'CREATE', 'TABLE', 'ORDER', 'BY', 'GROUP', 'LIMIT', 'AS', 'ON', 'SET',
  'VALUES', 'echo', 'fi', 'then', 'done', 'esac', 'local', 'readonly',
]);

function highlightLine(line: string, lang: string, keyPrefix: string): React.ReactNode {
  const lower = lang.toLowerCase();
  if (lower === 'diff' || lower === 'patch') {
    if (line.startsWith('+') && !line.startsWith('+++')) {
      return <span className="tok-add">{line}</span>;
    }
    if (line.startsWith('-') && !line.startsWith('---')) {
      return <span className="tok-del">{line}</span>;
    }
    if (line.startsWith('@@')) {
      return <span className="tok-type">{line}</span>;
    }
  }

  const isHashCommentLang = [
    'py', 'python', 'sh', 'bash', 'zsh', 'yaml', 'yml', 'toml', 'ruby', 'rb', 'r', 'sql',
  ].includes(lower);
  const pattern = isHashCommentLang
    ? /(#.*$|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|\b\d+(?:\.\d+)?\b|\b[A-Z][A-Za-z0-9_]*\b|\b[a-zA-Z_][a-zA-Z0-9_]*\b(?=\s*\()|\b[a-zA-Z_][a-zA-Z0-9_]*\b)/g
    : /(\/\/.*$|\/\*.*?\*\/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|\b\d+(?:\.\d+)?\b|\b[A-Z][A-Za-z0-9_]*\b|\b[a-zA-Z_][a-zA-Z0-9_]*\b(?=\s*\()|\b[a-zA-Z_][a-zA-Z0-9_]*\b)/g;

  const nodes: React.ReactNode[] = [];
  let last = 0;
  let idx = 0;
  let match: RegExpExecArray | null;

  while ((match = pattern.exec(line)) !== null) {
    if (match.index > last) {
      nodes.push(line.slice(last, match.index));
    }
    const tok = match[0];
    const key = `${keyPrefix}-${idx++}`;
    if (tok.startsWith('//') || tok.startsWith('/*') || (isHashCommentLang && tok.startsWith('#'))) {
      nodes.push(<span key={key} className="tok-com">{tok}</span>);
    } else if (tok.startsWith('"') || tok.startsWith("'") || tok.startsWith('`')) {
      nodes.push(<span key={key} className="tok-str">{tok}</span>);
    } else if (/^\d/.test(tok)) {
      nodes.push(<span key={key} className="tok-num">{tok}</span>);
    } else if (COMMON_KEYWORDS.has(tok)) {
      nodes.push(<span key={key} className="tok-kw">{tok}</span>);
    } else if (line[match.index + tok.length] === '(') {
      nodes.push(<span key={key} className="tok-fn">{tok}</span>);
    } else if (/^[A-Z]/.test(tok)) {
      nodes.push(<span key={key} className="tok-type">{tok}</span>);
    } else {
      nodes.push(tok);
    }
    last = match.index + tok.length;
  }
  if (last < line.length) {
    nodes.push(line.slice(last));
  }
  return nodes;
}

const CodeBlock: React.FC<{ language: string; code: string }> = ({ language, code }) => {
  const lines = useMemo(() => code.split('\n'), [code]);
  const isLong = lines.length > 26;
  const canPreview = language.toLowerCase() === 'html' || language.toLowerCase() === 'svg';

  const [copied, setCopied] = useState(false);
  const [copyFailed, setCopyFailed] = useState(false);
  const [wrapped, setWrapped] = useState(false);
  const [showLineNums, setShowLineNums] = useState(lines.length >= 4);
  const [collapsed, setCollapsed] = useState(false);
  const [previewMode, setPreviewMode] = useState(false);

  const handleCopy = () => {
    copyToClipboard(code)
      .then(() => {
        setCopyFailed(false);
        setCopied(true);
        setTimeout(() => setCopied(false), 1800);
      })
      .catch(() => {
        setCopied(false);
        setCopyFailed(true);
        setTimeout(() => setCopyFailed(false), 2200);
      });
  };

  const renderedLines = useMemo(() => {
    if (!language || language.toLowerCase() === 'text' || language.toLowerCase() === 'txt') {
      return lines;
    }
    return lines.map((ln, idx) => highlightLine(ln, language, `ln-${idx}`));
  }, [lines, language]);

  return (
    <div className="md-code-block">
      <div className="md-code-header">
        <span className="md-code-lang">
          {language || 'text'}
          {lines.length > 1 ? ` · ${lines.length}L` : ''}
        </span>
        <div className="md-code-header-actions">
          {canPreview && (
            <button
              type="button"
              className="md-copy-btn"
              onClick={() => setPreviewMode((v) => !v)}
              title={previewMode ? 'Show source' : 'Live preview'}
            >
              {previewMode ? <Code2 size={12} /> : <Eye size={12} />}
              <span>{previewMode ? 'Code' : 'Preview'}</span>
            </button>
          )}
          {!previewMode && lines.length >= 3 && (
            <button
              type="button"
              className="md-copy-btn"
              onClick={() => setShowLineNums((v) => !v)}
              title="Toggle line numbers"
            >
              <Hash size={12} />
            </button>
          )}
          {!previewMode && (
            <button
              type="button"
              className="md-copy-btn"
              onClick={() => setWrapped((v) => !v)}
              title="Toggle word wrap"
            >
              <WrapText size={12} />
            </button>
          )}
          {isLong && !previewMode && (
            <button
              type="button"
              className="md-copy-btn"
              onClick={() => setCollapsed((v) => !v)}
              title={collapsed ? 'Expand code' : 'Collapse code'}
            >
              {collapsed ? <ChevronDown size={12} /> : <ChevronUp size={12} />}
            </button>
          )}
          <button
            type="button"
            className={`md-copy-btn ${copyFailed ? 'failed' : ''}`}
            onClick={handleCopy}
          >
            {copied ? <Check size={12} /> : <Copy size={12} />}
            <span>{copyFailed ? 'Copy failed' : copied ? 'Copied' : 'Copy'}</span>
          </button>
        </div>
      </div>

      {previewMode ? (
        <iframe
          className="md-code-preview-frame"
          sandbox=""
          title="Code preview"
          srcDoc={
            language.toLowerCase() === 'svg'
              ? `<!doctype html><html><body style="margin:0;display:flex;align-items:center;justify-content:center;min-height:240px;background:#fff">${code}</body></html>`
              : code
          }
        />
      ) : collapsed ? (
        <pre className="md-code-pre">
          <code className="tok-com">… {lines.length} lines collapsed (click expand)</code>
        </pre>
      ) : (
        <pre className={`md-code-pre ${wrapped ? 'wrapped' : ''}`}>
          {showLineNums ? (
            <div className="md-code-with-lines">
              <div className="md-code-gutter" aria-hidden="true">
                {lines.map((_, idx) => (
                  <div key={idx}>{idx + 1}</div>
                ))}
              </div>
              <code>
                {renderedLines.map((rl, idx) => (
                  <div key={idx}>{rl || ' '}</div>
                ))}
              </code>
            </div>
          ) : (
            <code>
              {renderedLines.map((rl, idx) => (
                <React.Fragment key={idx}>
                  {rl}
                  {idx + 1 < renderedLines.length ? '\n' : ''}
                </React.Fragment>
              ))}
            </code>
          )}
        </pre>
      )}
    </div>
  );
};

const InlineCodeChip: React.FC<{ value: string }> = ({ value }) => {
  const [copied, setCopied] = useState(false);
  const isCommitHash = /^[0-9a-f]{7,40}$/.test(value);

  const handleClick = () => {
    copyToClipboard(value)
      .then(() => {
        setCopied(true);
        setTimeout(() => setCopied(false), 1200);
      })
      .catch(() => {});
  };

  return (
    <button
      type="button"
      onClick={handleClick}
      className={`md-inline-code md-inline-code-btn ${isCommitHash ? 'md-inline-hash' : ''} ${
        copied ? 'copied' : ''
      }`}
      title={copied ? 'Copied!' : 'Click to copy'}
    >
      {copied ? '✓ copied' : value}
    </button>
  );
};

const TableBlock: React.FC<{
  headers: string[];
  rows: string[][];
  keyPrefix: string;
}> = ({ headers, rows, keyPrefix }) => {
  const [copied, setCopied] = useState(false);

  const copyCsv = () => {
    const esc = (v: string) => `"${v.replace(/"/g, '""')}"`;
    const csv = [
      headers.map(esc).join(','),
      ...rows.map((r) => headers.map((_, ci) => esc(r[ci] || '')).join(',')),
    ].join('\n');
    copyToClipboard(csv)
      .then(() => {
        setCopied(true);
        setTimeout(() => setCopied(false), 1500);
      })
      .catch(() => {});
  };

  return (
    <div className="md-table-wrap">
      <div className="md-table-toolbar">
        <button type="button" className="md-copy-btn" onClick={copyCsv}>
          {copied ? <Check size={11} /> : <Table2 size={11} />}
          <span>{copied ? 'CSV copied' : 'Copy CSV'}</span>
        </button>
      </div>
      <table className="md-table">
        <thead>
          <tr>
            {headers.map((h, ci) => (
              <th key={ci}>{renderInline(h, `${keyPrefix}-h-${ci}`)}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {rows.map((r, ri) => (
            <tr key={ri}>
              {headers.map((_, ci) => (
                <td key={ci}>{renderInline(r[ci] || '', `${keyPrefix}-r-${ri}-${ci}`)}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
};

function renderInline(text: string, keyPrefix: string): React.ReactNode[] {
  const nodes: React.ReactNode[] = [];
  const tokenRegex =
    /(`[^`]+`|\*\*[^*]+\*\*|__[^_]+__|\*[^*\n]+\*|~~[^~]+~~|\[[^\]]+\]\([^)]+\)|https?:\/\/[^\s<>()]+)/g;

  let lastIndex = 0;
  let match: RegExpExecArray | null;
  let idx = 0;

  while ((match = tokenRegex.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(text.slice(lastIndex, match.index));
    }

    const token = match[0];
    const key = `${keyPrefix}-${idx++}`;

    if (token.startsWith('`') && token.endsWith('`')) {
      nodes.push(<InlineCodeChip key={key} value={token.slice(1, -1)} />);
    } else if (
      (token.startsWith('**') && token.endsWith('**')) ||
      (token.startsWith('__') && token.endsWith('__'))
    ) {
      nodes.push(<strong key={key}>{renderInline(token.slice(2, -2), `${key}-b`)}</strong>);
    } else if (token.startsWith('*') && token.endsWith('*')) {
      nodes.push(<em key={key}>{renderInline(token.slice(1, -1), `${key}-i`)}</em>);
    } else if (token.startsWith('~~') && token.endsWith('~~')) {
      nodes.push(<del key={key}>{renderInline(token.slice(2, -2), `${key}-s`)}</del>);
    } else if (token.startsWith('[')) {
      const linkMatch = /^\[([^\]]+)\]\(([^)]+)\)$/.exec(token);
      if (linkMatch) {
        const label = linkMatch[1];
        const href = linkMatch[2].trim();
        const isSafe =
          href.startsWith('http://') ||
          href.startsWith('https://') ||
          (href.startsWith('/') && !href.startsWith('//'));
        if (isSafe) {
          nodes.push(
            <a
              key={key}
              href={href}
              target="_blank"
              rel="noopener noreferrer"
              className="md-link"
            >
              {label}
            </a>
          );
        } else {
          nodes.push(label);
        }
      } else {
        nodes.push(token);
      }
    } else if (token.startsWith('http://') || token.startsWith('https://')) {
      const clean = token.replace(/[.,;:!?]+$/, '');
      const trail = token.slice(clean.length);
      nodes.push(
        <a
          key={key}
          href={clean}
          target="_blank"
          rel="noopener noreferrer"
          className="md-link"
        >
          {clean}
        </a>
      );
      if (trail) nodes.push(trail);
    }

    lastIndex = match.index + token.length;
  }

  if (lastIndex < text.length) {
    nodes.push(text.slice(lastIndex));
  }

  return nodes;
}

function isTableDivider(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed.includes('|') || !trimmed.includes('-')) return false;
  return /^\|?(\s*:?-+:?\s*\|)+\s*:?-+:?\s*\|?$/.test(trimmed);
}

function parseTableRow(line: string): string[] {
  let trimmed = line.trim();
  if (trimmed.startsWith('|')) trimmed = trimmed.slice(1);
  if (trimmed.endsWith('|')) trimmed = trimmed.slice(0, -1);
  return trimmed.split('|').map((cell) => cell.trim());
}

export const MarkdownContent: React.FC<MarkdownContentProps> = ({ content }) => {
  const lines = content.replace(/\r\n/g, '\n').split('\n');
  const elements: React.ReactNode[] = [];

  let i = 0;
  let blockKey = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Fenced code block
    const fenceMatch = /^```(\S*)\s*$/.exec(line.trim());
    if (fenceMatch) {
      const lang = fenceMatch[1] || '';
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !lines[i].trim().startsWith('```')) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++;
      elements.push(
        <CodeBlock key={`b-${blockKey++}`} language={lang} code={codeLines.join('\n')} />
      );
      continue;
    }

    // Blank line
    if (!line.trim()) {
      i++;
      continue;
    }

    // Horizontal rule
    if (/^\s*(?:---|\*\*\*|___)\s*$/.test(line)) {
      elements.push(<hr key={`b-${blockKey++}`} className="md-hr" />);
      i++;
      continue;
    }

    // Heading h1-h6
    const headingMatch = /^(#{1,6})\s+(.+)$/.exec(line);
    if (headingMatch) {
      const level = headingMatch[1].length;
      const text = headingMatch[2];
      const key = `b-${blockKey++}`;
      const children = renderInline(text, key);
      if (level === 1) elements.push(<h1 key={key} className="md-h1">{children}</h1>);
      else if (level === 2) elements.push(<h2 key={key} className="md-h2">{children}</h2>);
      else if (level === 3) elements.push(<h3 key={key} className="md-h3">{children}</h3>);
      else elements.push(<h4 key={key} className="md-h4">{children}</h4>);
      i++;
      continue;
    }

    // Table
    if (line.includes('|') && i + 1 < lines.length && isTableDivider(lines[i + 1])) {
      const headers = parseTableRow(line);
      i += 2;
      const rows: string[][] = [];
      while (i < lines.length && lines[i].includes('|') && lines[i].trim() !== '') {
        rows.push(parseTableRow(lines[i]));
        i++;
      }
      elements.push(
        <TableBlock
          key={`b-${blockKey++}`}
          headers={headers}
          rows={rows}
          keyPrefix={`tbl-${blockKey}`}
        />
      );
      continue;
    }

    // Blockquote & GitHub-style Callouts (> [!NOTE|TIP|IMPORTANT|WARNING|CAUTION])
    if (line.trimStart().startsWith('>')) {
      const quoteLines: string[] = [];
      while (i < lines.length && lines[i].trimStart().startsWith('>')) {
        quoteLines.push(lines[i].replace(/^\s*>\s?/, ''));
        i++;
      }
      const key = `b-${blockKey++}`;
      const alertMatch = /^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\]\s*(.*)$/i.exec(
        quoteLines[0] || ''
      );
      if (alertMatch) {
        const kind = alertMatch[1].toLowerCase();
        const bodyLines = alertMatch[2]
          ? [alertMatch[2], ...quoteLines.slice(1)]
          : quoteLines.slice(1);
        elements.push(
          <div key={key} className={`md-callout md-callout-${kind}`}>
            <div className="md-callout-title">{kind}</div>
            {bodyLines.map((ql, qi) => (
              <p key={qi}>{renderInline(ql, `${key}-${qi}`)}</p>
            ))}
          </div>
        );
      } else {
        elements.push(
          <blockquote key={key} className="md-blockquote">
            {quoteLines.map((ql, qi) => (
              <p key={qi}>{renderInline(ql, `${key}-${qi}`)}</p>
            ))}
          </blockquote>
        );
      }
      continue;
    }

    // Unordered list (with GFM task checkboxes support)
    if (/^\s*[-*+]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*[-*+]\s+/.test(lines[i])) {
        items.push(lines[i].replace(/^\s*[-*+]\s+/, ''));
        i++;
      }
      const key = `b-${blockKey++}`;
      elements.push(
        <ul key={key} className="md-list">
          {items.map((item, li) => {
            const taskMatch = /^\[( |x|X)\]\s+(.*)$/.exec(item);
            if (taskMatch) {
              const checked = taskMatch[1].toLowerCase() === 'x';
              return (
                <li key={li} className="md-task-item">
                  <input
                    type="checkbox"
                    className="md-task-check"
                    checked={checked}
                    readOnly
                  />
                  <span>{renderInline(taskMatch[2], `${key}-${li}`)}</span>
                </li>
              );
            }
            return <li key={li}>{renderInline(item, `${key}-${li}`)}</li>;
          })}
        </ul>
      );
      continue;
    }

    // Ordered list
    if (/^\s*\d+\.\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
        items.push(lines[i].replace(/^\s*\d+\.\s+/, ''));
        i++;
      }
      const key = `b-${blockKey++}`;
      elements.push(
        <ol key={key} className="md-list md-list-ordered">
          {items.map((item, li) => (
            <li key={li}>{renderInline(item, `${key}-${li}`)}</li>
          ))}
        </ol>
      );
      continue;
    }

    // Paragraph (collect consecutive plain lines)
    const paraLines: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() !== '' &&
      !lines[i].trim().startsWith('```') &&
      !/^(#{1,6})\s+/.test(lines[i]) &&
      !/^\s*[-*+]\s+/.test(lines[i]) &&
      !/^\s*\d+\.\s+/.test(lines[i]) &&
      !lines[i].trimStart().startsWith('>') &&
      !/^\s*(?:---|\*\*\*|___)\s*$/.test(lines[i])
    ) {
      paraLines.push(lines[i]);
      i++;
    }

    const key = `b-${blockKey++}`;
    elements.push(
      <p key={key} className="md-p">
        {paraLines.map((pl, pi) => (
          <React.Fragment key={pi}>
            {pi > 0 && <br />}
            {renderInline(pl, `${key}-${pi}`)}
          </React.Fragment>
        ))}
      </p>
    );
  }

  return <div className="md-root">{elements}</div>;
};
