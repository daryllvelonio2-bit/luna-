import React, { useEffect, useRef } from 'react';
import { Check, ChevronDown, Laptop, RefreshCw, Smartphone, Tablet } from 'lucide-react';
import type { BrowserDevice } from './types';

export type DeviceKind = 'desktop' | 'laptop' | 'tablet' | 'phone';

export interface DeviceOption extends BrowserDevice {
  kind: DeviceKind;
  group: string;
}

/** CSS viewport sizes (what media queries see), tallest-first per group. */
export const DEVICES: DeviceOption[] = [
  { id: 'fit', name: 'Fit pane', kind: 'laptop', group: 'Responsive', width: 0, height: 0, fit: true },
  { id: 'desktop-1920', name: 'Desktop 1920', kind: 'desktop', group: 'Desktop', width: 1920, height: 1080 },
  { id: 'desktop-1440', name: 'Desktop 1440', kind: 'desktop', group: 'Desktop', width: 1440, height: 900 },
  { id: 'desktop-1280', name: 'Desktop 1280', kind: 'desktop', group: 'Desktop', width: 1280, height: 800 },
  { id: 'laptop-1366', name: 'Laptop 1366', kind: 'laptop', group: 'Desktop', width: 1366, height: 768 },
  { id: 'ipad-pro-12', name: 'iPad Pro 12.9″', kind: 'tablet', group: 'Tablet', width: 1024, height: 1366, deviceScaleFactor: 2, mobile: true, hasTouch: true },
  { id: 'ipad-10', name: 'iPad 10.9″', kind: 'tablet', group: 'Tablet', width: 820, height: 1180, deviceScaleFactor: 2, mobile: true, hasTouch: true },
  { id: 'ipad-mini', name: 'iPad mini', kind: 'tablet', group: 'Tablet', width: 768, height: 1024, deviceScaleFactor: 2, mobile: true, hasTouch: true },
  { id: 'iphone-16pm', name: 'iPhone 16 Pro Max', kind: 'phone', group: 'Phone', width: 440, height: 956, deviceScaleFactor: 3, mobile: true, hasTouch: true, userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1' },
  { id: 'iphone-16', name: 'iPhone 16', kind: 'phone', group: 'Phone', width: 393, height: 852, deviceScaleFactor: 3, mobile: true, hasTouch: true, userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1' },
  { id: 'iphone-se', name: 'iPhone SE', kind: 'phone', group: 'Phone', width: 375, height: 667, deviceScaleFactor: 2, mobile: true, hasTouch: true, userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1' },
  { id: 'galaxy-s24', name: 'Galaxy S24', kind: 'phone', group: 'Phone', width: 412, height: 915, deviceScaleFactor: 2.625, mobile: true, hasTouch: true, userAgent: 'Mozilla/5.0 (Linux; Android 14; SM-S921B) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36' },
  { id: 'pixel-8', name: 'Pixel 8', kind: 'phone', group: 'Phone', width: 412, height: 915, deviceScaleFactor: 2.625, mobile: true, hasTouch: true, userAgent: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36' },
  { id: 'galaxy-fold', name: 'Galaxy Z Fold', kind: 'phone', group: 'Phone', width: 344, height: 882, deviceScaleFactor: 2.5, mobile: true, hasTouch: true, userAgent: 'Mozilla/5.0 (Linux; Android 14; SM-F946B) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36' },
];

const KIND_ICON: Record<DeviceKind, typeof Laptop> = {
  desktop: Laptop,
  laptop: Laptop,
  tablet: Tablet,
  phone: Smartphone,
};

export function deviceKindIcon(kind: DeviceKind, size = 13) {
  const Icon = KIND_ICON[kind];
  return <Icon size={size} />;
}

/** The trigger icon: a laptop with a phone in front of it (the switch-view glyph). */
export function DeviceSwitchIcon({ size = 16 }: { size?: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <rect x="2.5" y="4" width="15" height="11" rx="1.5" />
      <path d="M1 18.5h17" />
      <rect x="13" y="9" width="8" height="12" rx="2" fill="var(--bg-sidebar, #17181c)" />
      <path d="M16 17.8h2" />
    </svg>
  );
}

interface DeviceSwitcherProps {
  devices: DeviceOption[];
  value: string;
  open: boolean;
  onToggle: () => void;
  onClose: () => void;
  onSelect: (device: DeviceOption) => void;
  onRotate: () => void;
}

export const DeviceSwitcher: React.FC<DeviceSwitcherProps> = ({
  devices,
  value,
  open,
  onToggle,
  onClose,
  onSelect,
  onRotate,
}) => {
  const current = devices.find((d) => d.id === value) ?? devices[0];
  const wrapRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onDoc = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) onClose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('mousedown', onDoc);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('mousedown', onDoc);
      document.removeEventListener('keydown', onKey);
    };
  }, [open, onClose]);

  const groups: string[] = [];
  for (const d of devices) {
    if (!groups.includes(d.group)) groups.push(d.group);
  }

  return (
    <div ref={wrapRef} className="browser-device-switcher">
      <button
        type="button"
        className={`browser-icon-btn ${open ? 'active' : ''}`}
        onClick={onToggle}
        title={`View as: ${current.name}${current.fit ? '' : ` — ${current.width}×${current.height}`}`}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-label="Switch device view"
      >
        <DeviceSwitchIcon size={16} />
      </button>
      {open && (
        <div className="browser-device-menu" role="menu" aria-label="Device view">
          <div className="browser-device-menu-head">
            <span>Device view</span>
            {!current.fit && (
              <button type="button" className="browser-device-rotate" onClick={onRotate} title="Rotate viewport">
                <RefreshCw size={11} />
                <span>{current.width > current.height ? 'Portrait' : 'Landscape'}</span>
              </button>
            )}
          </div>
          <div className="browser-device-list">
            {groups.map((group) => (
              <div key={group} className="browser-device-group">
                <div className="browser-device-group-label">{group}</div>
                {devices
                  .filter((d) => d.group === group)
                  .map((d) => (
                    <button
                      key={d.id}
                      type="button"
                      role="menuitemradio"
                      aria-checked={d.id === value}
                      className={`browser-device-item ${d.id === value ? 'active' : ''}`}
                      onClick={() => {
                        onSelect(d);
                        onClose();
                      }}
                    >
                      <span className="browser-device-item-icon">{deviceKindIcon(d.kind)}</span>
                      <span className="browser-device-item-main">
                        <span className="browser-device-item-name">{d.name}</span>
                        <span className="browser-device-item-size">
                          {d.fit ? 'pane size' : `${d.width}×${d.height}${d.mobile ? ' · touch' : ''}`}
                        </span>
                      </span>
                      {d.id === value && <Check size={13} className="browser-device-item-check" />}
                    </button>
                  ))}
              </div>
            ))}
          </div>
          <div className="browser-device-menu-foot">
            <ChevronDown size={11} />
            <span>
              {current.fit
                ? `Fitting pane — ${current.width}×${current.height}`
                : `${current.width}×${current.height} — simulated`}
            </span>
          </div>
        </div>
      )}
    </div>
  );
};
