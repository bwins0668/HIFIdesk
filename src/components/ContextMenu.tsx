import React, { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';

export interface ContextMenuItem {
  label: string;
  icon?: React.ReactNode;
  onClick: () => void;
  danger?: boolean;
  dividerBefore?: boolean;
  disabled?: boolean;
}

export interface ContextMenuProps {
  x: number;
  y: number;
  items: ContextMenuItem[];
  onClose: () => void;
}

export const ContextMenu: React.FC<ContextMenuProps> = ({ x, y, items, onClose }) => {
  const menuRef = useRef<HTMLDivElement | null>(null);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: x, top: y });

  useLayoutEffect(() => {
    const el = menuRef.current;
    if (!el) return;
    const rect = el.getBoundingClientRect();
    const pad = 8;
    const bottomSafeMargin = 88;
    const maxLeft = Math.max(pad, window.innerWidth - rect.width - pad);
    const maxTop = Math.max(pad, window.innerHeight - rect.height - bottomSafeMargin);
    const rawLeft = x + rect.width > window.innerWidth - pad ? x - rect.width : x;
    const rawTop =
      y + rect.height > window.innerHeight - bottomSafeMargin ? y - rect.height : y;
    setPos({
      left: Math.min(Math.max(pad, rawLeft), maxLeft),
      top: Math.min(Math.max(pad, rawTop), maxTop),
    });
  }, [x, y, items]);

  useEffect(() => {
    const handleMouseDown = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        onClose();
      }
    };
    const handleContextMenu = (e: MouseEvent) => {
      if (menuRef.current && !menuRef.current.contains(e.target as Node)) {
        onClose();
      }
    };
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    const handleScroll = (e: Event) => {
      if (menuRef.current && e.target instanceof Node && menuRef.current.contains(e.target)) {
        return;
      }
      onClose();
    };
    const handleResize = () => onClose();

    window.addEventListener('mousedown', handleMouseDown, true);
    window.addEventListener('contextmenu', handleContextMenu, true);
    window.addEventListener('keydown', handleKeyDown, true);
    window.addEventListener('scroll', handleScroll, true);
    window.addEventListener('resize', handleResize);
    return () => {
      window.removeEventListener('mousedown', handleMouseDown, true);
      window.removeEventListener('contextmenu', handleContextMenu, true);
      window.removeEventListener('keydown', handleKeyDown, true);
      window.removeEventListener('scroll', handleScroll, true);
      window.removeEventListener('resize', handleResize);
    };
  }, [onClose]);

  if (typeof document === 'undefined' || items.length === 0) return null;

  return createPortal(
    <div
      ref={menuRef}
      role="menu"
      style={{ left: pos.left, top: pos.top }}
      onContextMenu={(e) => e.preventDefault()}
      className="fixed z-[100] min-w-[184px] max-w-[260px] max-h-[calc(100vh-96px)] overflow-y-auto overscroll-contain rounded-lg bg-[#161920] border border-white/[0.1] shadow-2xl py-1 select-none"
    >
      {items.map((item, idx) => (
        <React.Fragment key={`${item.label}-${idx}`}>
          {item.dividerBefore && idx > 0 && (
            <div className="my-1 border-t border-white/[0.07]" role="separator" />
          )}
          <button
            type="button"
            role="menuitem"
            disabled={item.disabled}
            title={item.label}
            onClick={() => {
              if (item.disabled) return;
              onClose();
              item.onClick();
            }}
            className={`w-full px-3 py-1.5 text-left text-[12px] flex items-center gap-2.5 min-w-0 transition-colors disabled:opacity-40 disabled:pointer-events-none ${
              item.danger
                ? 'text-rose-400 hover:bg-rose-500/12'
                : 'text-[#ECEEF2] hover:bg-white/[0.07]'
            }`}
          >
            {item.icon && (
              <span
                className={`w-3.5 h-3.5 shrink-0 flex items-center justify-center ${
                  item.danger ? 'text-rose-400' : 'text-[#9BA1AE]'
                }`}
              >
                {item.icon}
              </span>
            )}
            <span title={item.label} className="truncate min-w-0 flex-1">
              {item.label}
            </span>
          </button>
        </React.Fragment>
      ))}
    </div>,
    document.body,
  );
};
