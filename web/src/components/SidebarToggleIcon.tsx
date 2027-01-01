import React from 'react';

interface SidebarToggleIconProps {
  side: 'left' | 'right';
  open?: boolean;
  size?: number;
  className?: string;
}

/** Clean panel glyph used for the left sidebar and right side-panel toggles. */
export const SidebarToggleIcon: React.FC<SidebarToggleIconProps> = ({
  side,
  open = true,
  size = 16,
  className,
}) => {
  const isLeft = side === 'left';
  const fill = isLeft
    ? 'M9.5 4H6.5A3.5 3.5 0 0 0 3 7.5v9A3.5 3.5 0 0 0 6.5 20h3z'
    : 'M14.5 4h3A3.5 3.5 0 0 1 21 7.5v9a3.5 3.5 0 0 1-3.5 3.5h-3z';

  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.75}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={className}
      aria-hidden="true"
    >
      <rect x="3" y="4" width="18" height="16" rx="3.5" />
      <path d={fill} fill="currentColor" stroke="none" opacity={open ? 0.24 : 0.12} />
      <path d={isLeft ? 'M9.5 4v16' : 'M14.5 4v16'} opacity="0.65" />
    </svg>
  );
};
