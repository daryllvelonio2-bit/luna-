import React, { useEffect, useState } from 'react';
import {
  Crop,
  Maximize2,
  Minimize2,
  MousePointer2,
  MousePointerClick,
  Move,
} from 'lucide-react';
import type { BrowserMode } from './types';

interface RadialToolMenuProps {
  open: boolean;
  anchor: { x: number; y: number };
  mode: BrowserMode;
  isOpen: boolean;
  isFullscreen: boolean;
  changesCount: number;
  containerSize: { w: number; h: number };
  onSelectMode: (mode: BrowserMode) => void;
  onToggleFullscreen: () => void;
  onClose: () => void;
}

const RADIUS_PX = 62;
const MENU_HALF_PX = 96;

interface RadialNode {
  id: string;
  label: string;
  hint: string;
  dx: number;
  dy: number;
  delayMs: number;
  active: boolean;
  disabled: boolean;
  icon: React.ReactNode;
  badge?: number;
  onPick: () => void;
}

export const RadialToolMenu: React.FC<RadialToolMenuProps> = ({
  open,
  anchor,
  mode,
  isOpen,
  isFullscreen,
  changesCount,
  containerSize,
  onSelectMode,
  onToggleFullscreen,
  onClose,
}) => {
  const [rendered, setRendered] = useState(open);
  const [visible, setVisible] = useState(false);
  const [hoveredId, setHoveredId] = useState<string | null>(null);

  useEffect(() => {
    if (open) {
      setRendered(true);
      const raf = requestAnimationFrame(() => {
        setVisible(true);
      });
      return () => cancelAnimationFrame(raf);
    }
    setVisible(false);
    setHoveredId(null);
    const t = window.setTimeout(() => setRendered(false), 180);
    return () => window.clearTimeout(t);
  }, [open]);

  if (!rendered) return null;

  // Clamp center safely inside the container bounds so satellite circles never clip.
  const cx = Math.max(
    MENU_HALF_PX,
    Math.min(Math.max(MENU_HALF_PX, containerSize.w - MENU_HALF_PX), anchor.x),
  );
  const cy = Math.max(
    MENU_HALF_PX,
    Math.min(Math.max(MENU_HALF_PX, containerSize.h - MENU_HALF_PX), anchor.y),
  );

  const nodes: RadialNode[] = [
    {
      id: 'browse',
      label: 'Browse',
      hint: 'V',
      dx: 0,
      dy: 0,
      delayMs: 0,
      active: mode === 'browse',
      disabled: false,
      icon: <MousePointer2 size={18} />,
      onPick: () => {
        onSelectMode('browse');
        onClose();
      },
    },
    {
      id: 'capture-element',
      label: 'Pick',
      hint: 'P',
      dx: 0,
      dy: -RADIUS_PX,
      delayMs: 24,
      active: mode === 'capture-element',
      disabled: !isOpen,
      icon: <MousePointerClick size={17} />,
      onPick: () => {
        onSelectMode('capture-element');
        onClose();
      },
    },
    {
      id: 'capture-region',
      label: 'Region',
      hint: 'R',
      dx: RADIUS_PX,
      dy: 0,
      delayMs: 48,
      active: mode === 'capture-region',
      disabled: !isOpen,
      icon: <Crop size={17} />,
      onPick: () => {
        onSelectMode('capture-region');
        onClose();
      },
    },
    {
      id: 'edit',
      label: 'Edit',
      hint: 'E',
      dx: 0,
      dy: RADIUS_PX,
      delayMs: 72,
      active: mode === 'edit',
      disabled: !isOpen,
      icon: <Move size={17} />,
      badge: changesCount > 0 ? changesCount : undefined,
      onPick: () => {
        onSelectMode('edit');
        onClose();
      },
    },
    {
      id: 'fullscreen',
      label: isFullscreen ? 'Exit Full' : 'Fullscreen',
      hint: 'Shift+F',
      dx: -RADIUS_PX,
      dy: 0,
      delayMs: 96,
      active: isFullscreen,
      disabled: !isOpen,
      icon: isFullscreen ? <Minimize2 size={16} /> : <Maximize2 size={16} />,
      onPick: () => {
        onToggleFullscreen();
        onClose();
      },
    },
  ];

  const activeHover = nodes.find((n) => n.id === hoveredId) ?? null;

  return (
    <div
      className={`radial-backdrop ${visible ? 'open' : ''}`}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
      onContextMenu={(e) => {
        e.preventDefault();
        onClose();
      }}
    >
      <div
        className={`radial-wheel ${visible ? 'open' : ''}`}
        style={{ left: cx, top: cy }}
        role="menu"
        aria-label="Browser tool selector"
      >
        <div className={`radial-ring ${visible ? 'open' : ''}`} />
        {nodes.map((node) => {
          const isCenter = node.dx === 0 && node.dy === 0;
          const isHovered = hoveredId === node.id;
          const tx = visible ? node.dx : 0;
          const ty = visible ? node.dy : 0;
          const scale = !visible ? 0.45 : isHovered ? 1.18 : 1;
          return (
            <button
              key={node.id}
              type="button"
              role="menuitem"
              disabled={node.disabled}
              className={`radial-node ${isCenter ? 'center' : ''} ${node.active ? 'active' : ''} ${isHovered ? 'hovered' : ''}`}
              style={{
                transform: `translate(-50%, -50%) translate3d(${tx}px, ${ty}px, 0) scale(${scale})`,
                transitionDelay: visible ? `${node.delayMs}ms` : '0ms',
                opacity: visible ? (node.disabled ? 0.35 : 1) : 0,
              }}
              onMouseEnter={() => !node.disabled && setHoveredId(node.id)}
              onMouseLeave={() => setHoveredId((cur) => (cur === node.id ? null : cur))}
              onClick={node.onPick}
              title={`${node.label} (${node.hint})`}
            >
              {node.icon}
              {node.badge !== undefined && <span className="radial-badge">{node.badge}</span>}
            </button>
          );
        })}

        <div className={`radial-caption ${activeHover ? 'show' : ''}`}>
          {activeHover ? (
            <>
              <span>{activeHover.label}</span>
              <kbd>{activeHover.hint}</kbd>
            </>
          ) : null}
        </div>
      </div>
    </div>
  );
};
