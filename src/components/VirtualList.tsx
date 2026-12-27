import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useAppStore } from '../store/useAppStore';

function useScrollViewport(
  resetScrollKey?: string | number,
  defaultHeight = 600,
  scrollPositionRef?: React.MutableRefObject<number>,
  restoreScrollToken?: number,
) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const rafRef = useRef<number | null>(null);
  const prevResetKeyRef = useRef<string | number | undefined>(resetScrollKey);
  const [scrollTop, setScrollTop] = useState(() =>
    Math.max(0, scrollPositionRef?.current || 0),
  );
  const [viewportHeight, setViewportHeight] = useState(defaultHeight);
  const [viewportWidth, setViewportWidth] = useState(0);

  const handleScroll = useCallback(() => {
    if (rafRef.current !== null) return;
    rafRef.current = window.requestAnimationFrame(() => {
      rafRef.current = null;
      const el = containerRef.current;
      if (el && el.clientHeight > 0) {
        const nextTop = el.scrollTop;
        setScrollTop(nextTop);
        if (scrollPositionRef) {
          scrollPositionRef.current = nextTop;
        }
      }
    });
  }, [scrollPositionRef]);

  useEffect(() => {
    const el = containerRef.current;
    if (!el) return;

    const measure = () => {
      const nextH = el.clientHeight;
      const nextW = el.clientWidth;
      if (nextH > 0) setViewportHeight(nextH);
      if (nextW > 0) setViewportWidth(nextW);
    };

    measure();

    if (typeof ResizeObserver !== 'undefined') {
      const ro = new ResizeObserver(() => {
        measure();
      });
      ro.observe(el);
      return () => {
        ro.disconnect();
      };
    }

    window.addEventListener('resize', measure);
    return () => {
      window.removeEventListener('resize', measure);
    };
  }, []);

  useEffect(() => {
    return () => {
      if (rafRef.current !== null) {
        window.cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
    };
  }, []);

  useEffect(() => {
    if (prevResetKeyRef.current === resetScrollKey) return;
    prevResetKeyRef.current = resetScrollKey;
    if (resetScrollKey === undefined) return;
    const el = containerRef.current;
    if (el && el.scrollTop !== 0) {
      el.scrollTop = 0;
    }
    setScrollTop(0);
    if (scrollPositionRef) {
      scrollPositionRef.current = 0;
    }
  }, [resetScrollKey, scrollPositionRef]);

  useEffect(() => {
    if (!scrollPositionRef) return;
    const targetTop = Math.max(0, scrollPositionRef.current || 0);
    if (targetTop <= 0) return;
    let innerId = 0;
    const apply = () => {
      const el = containerRef.current;
      if (!el) return;
      el.scrollTop = targetTop;
      setScrollTop(targetTop);
    };
    apply();
    const outerId = window.requestAnimationFrame(() => {
      apply();
      innerId = window.requestAnimationFrame(apply);
    });
    return () => {
      window.cancelAnimationFrame(outerId);
      if (innerId) window.cancelAnimationFrame(innerId);
    };
  }, [scrollPositionRef]);

  useEffect(() => {
    if (restoreScrollToken === undefined || restoreScrollToken === 0 || !scrollPositionRef) return;
    const targetTop = Math.max(0, scrollPositionRef.current || 0);
    let innerId = 0;
    const apply = () => {
      const el = containerRef.current;
      if (!el) return;
      el.scrollTop = targetTop;
      setScrollTop(targetTop);
    };
    apply();
    const id = window.requestAnimationFrame(() => {
      apply();
      innerId = window.requestAnimationFrame(apply);
    });
    return () => {
      window.cancelAnimationFrame(id);
      if (innerId) window.cancelAnimationFrame(innerId);
    };
  }, [restoreScrollToken, scrollPositionRef]);

  return {
    containerRef,
    scrollTop,
    viewportHeight,
    viewportWidth,
    handleScroll,
  };
}

// ============================================================================
// VirtualList<T> — Generic Fixed-Height Vertical List Virtualizer
// ============================================================================

export interface VirtualListProps<T> {
  items: readonly T[];
  itemHeight: number;
  overscan?: number;
  getKey: (item: T, index: number) => string | number;
  renderItem: (item: T, index: number) => React.ReactNode;
  className?: string;
  innerClassName?: string;
  emptyState?: React.ReactNode;
  resetScrollKey?: string | number;
  scrollPositionRef?: React.MutableRefObject<number>;
  restoreScrollToken?: number;
  hasFloatingBar?: boolean;
}

export function VirtualList<T>({
  items,
  itemHeight,
  overscan = 10,
  getKey,
  renderItem,
  className = 'h-[calc(100vh-300px)] min-h-[420px] overflow-y-auto',
  innerClassName = '',
  emptyState = null,
  resetScrollKey,
  scrollPositionRef,
  restoreScrollToken,
  hasFloatingBar,
}: VirtualListProps<T>): React.ReactElement | null {
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const { containerRef, scrollTop, viewportHeight, handleScroll } = useScrollViewport(
    resetScrollKey,
    600,
    scrollPositionRef,
    restoreScrollToken,
  );

  const safeRowHeight = Math.max(1, itemHeight);
  const totalCount = items.length;
  const totalHeight = totalCount * safeRowHeight;

  const { startIdx, endIdx, offsetTop } = useMemo(() => {
    if (totalCount === 0) {
      return { startIdx: 0, endIdx: 0, offsetTop: 0 };
    }
    const maxScroll = Math.max(0, totalHeight - viewportHeight);
    const clampedTop = Math.max(0, Math.min(scrollTop, maxScroll));
    const visibleStart = Math.floor(clampedTop / safeRowHeight);
    const visibleCount = Math.ceil(viewportHeight / safeRowHeight);
    const start = Math.max(0, visibleStart - overscan);
    const end = Math.min(totalCount, visibleStart + visibleCount + overscan);
    return {
      startIdx: start,
      endIdx: end,
      offsetTop: start * safeRowHeight,
    };
  }, [totalCount, totalHeight, viewportHeight, scrollTop, safeRowHeight, overscan]);

  if (totalCount === 0) {
    return emptyState ? <>{emptyState}</> : null;
  }

  const resolvedClassName =
    /\bpb-\d+\b/.test(className) || /\bmax-h-\[calc\(72vh/.test(className)
      ? className
      : `${className} ${hasFloatingBar || abCompareActive ? 'pb-36' : 'pb-24'}`;

  return (
    <div ref={containerRef} onScroll={handleScroll} className={resolvedClassName}>
      <div style={{ height: totalHeight, position: 'relative' }}>
        <div
          className={innerClassName}
          style={{
            position: 'absolute',
            top: offsetTop,
            left: 0,
            right: 0,
          }}
        >
          {items.slice(startIdx, endIdx).map((item, offset) => {
            const idx = startIdx + offset;
            return (
              <div key={getKey(item, idx)} style={{ height: safeRowHeight }}>
                {renderItem(item, idx)}
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}

// ============================================================================
// VirtualTable<T> — Sticky-Header Native Table Virtualizer (13,000+ rows @ 60fps)
// ============================================================================

export interface VirtualTableProps<T> {
  items: readonly T[];
  rowHeight?: number;
  overscan?: number;
  colSpan: number;
  header: React.ReactNode;
  renderRow: (item: T, index: number) => React.ReactNode;
  className?: string;
  tableClassName?: string;
  theadClassName?: string;
  tbodyClassName?: string;
  emptyState?: React.ReactNode;
  resetScrollKey?: string | number;
  scrollPositionRef?: React.MutableRefObject<number>;
  restoreScrollToken?: number;
  hasFloatingBar?: boolean;
}

export function VirtualTable<T>({
  items,
  rowHeight = 56,
  overscan = 14,
  colSpan,
  header,
  renderRow,
  className = 'h-[calc(100vh-300px)] min-h-[420px] overflow-auto',
  tableClassName = 'w-full text-left border-collapse',
  theadClassName = 'sticky top-0 z-10 bg-[#101217]',
  tbodyClassName = 'text-[13px]',
  emptyState = null,
  resetScrollKey,
  scrollPositionRef,
  restoreScrollToken,
  hasFloatingBar,
}: VirtualTableProps<T>): React.ReactElement | null {
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const { containerRef, scrollTop, viewportHeight, handleScroll } = useScrollViewport(
    resetScrollKey,
    600,
    scrollPositionRef,
    restoreScrollToken,
  );

  const safeRowHeight = Math.max(1, rowHeight);
  const totalCount = items.length;
  const totalHeight = totalCount * safeRowHeight;

  const { startIdx, endIdx, topPad, bottomPad } = useMemo(() => {
    if (totalCount === 0) {
      return { startIdx: 0, endIdx: 0, topPad: 0, bottomPad: 0 };
    }
    const maxScroll = Math.max(0, totalHeight - viewportHeight);
    const clampedTop = Math.max(0, Math.min(scrollTop, maxScroll));
    const visibleStart = Math.floor(clampedTop / safeRowHeight);
    const visibleCount = Math.ceil(viewportHeight / safeRowHeight);
    const start = Math.max(0, visibleStart - overscan);
    const end = Math.min(totalCount, visibleStart + visibleCount + overscan);
    return {
      startIdx: start,
      endIdx: end,
      topPad: start * safeRowHeight,
      bottomPad: Math.max(0, (totalCount - end) * safeRowHeight),
    };
  }, [totalCount, totalHeight, viewportHeight, scrollTop, safeRowHeight, overscan]);

  if (totalCount === 0) {
    return emptyState ? <>{emptyState}</> : null;
  }

  const resolvedClassName = /\bpb-\d+\b/.test(className)
    ? className
    : `${className} ${hasFloatingBar || abCompareActive ? 'pb-36' : 'pb-24'}`;

  return (
    <div ref={containerRef} onScroll={handleScroll} className={resolvedClassName}>
      <table className={tableClassName}>
        <thead className={theadClassName}>{header}</thead>
        <tbody className={tbodyClassName}>
          {topPad > 0 && (
            <tr aria-hidden="true" className="pointer-events-none border-0">
              <td colSpan={colSpan} style={{ height: topPad, padding: 0, border: 0 }} />
            </tr>
          )}
          {items.slice(startIdx, endIdx).map((item, offset) =>
            renderRow(item, startIdx + offset),
          )}
          {bottomPad > 0 && (
            <tr aria-hidden="true" className="pointer-events-none border-0">
              <td colSpan={colSpan} style={{ height: bottomPad, padding: 0, border: 0 }} />
            </tr>
          )}
        </tbody>
      </table>
    </div>
  );
}

// ============================================================================
// VirtualGrid<T> — Responsive Multi-Column Cover Grid Virtualizer
// ============================================================================

export interface VirtualGridProps<T> {
  items: readonly T[];
  minItemWidth?: number;
  gap?: number;
  minColumns?: number;
  maxColumns?: number;
  /** Extra vertical height beneath the square cover for metadata/buttons. */
  metaHeight?: number;
  /** Fixed card height override. Defaults to computed square cover width + metaHeight. */
  itemHeight?: number;
  overscanRows?: number;
  getKey: (item: T, index: number) => string | number;
  renderItem: (item: T, index: number) => React.ReactNode;
  className?: string;
  emptyState?: React.ReactNode;
  resetScrollKey?: string | number;
  scrollPositionRef?: React.MutableRefObject<number>;
  restoreScrollToken?: number;
  hasFloatingBar?: boolean;
}

export function VirtualGrid<T>({
  items,
  minItemWidth = 185,
  gap = 16,
  minColumns = 2,
  maxColumns = 6,
  metaHeight = 108,
  itemHeight,
  overscanRows = 3,
  getKey,
  renderItem,
  className = 'h-[calc(100vh-300px)] min-h-[420px] overflow-y-auto pr-1',
  emptyState = null,
  resetScrollKey,
  scrollPositionRef,
  restoreScrollToken,
  hasFloatingBar,
}: VirtualGridProps<T>): React.ReactElement | null {
  const abCompareActive = useAppStore((s) => s.abCompare.active);
  const { containerRef, scrollTop, viewportHeight, viewportWidth, handleScroll } =
    useScrollViewport(resetScrollKey, 600, scrollPositionRef, restoreScrollToken);

  // Measure actual inner content width (excluding scrollbar & padding)
  const contentRef = useRef<HTMLDivElement | null>(null);
  const [contentWidth, setContentWidth] = useState(0);

  useEffect(() => {
    const el = contentRef.current;
    if (!el) return;

    const measure = () => {
      const w = el.clientWidth;
      if (w > 0) setContentWidth(w);
    };

    measure();

    if (typeof ResizeObserver !== 'undefined') {
      const ro = new ResizeObserver(() => {
        measure();
      });
      ro.observe(el);
      return () => {
        ro.disconnect();
      };
    }

    window.addEventListener('resize', measure);
    return () => {
      window.removeEventListener('resize', measure);
    };
  }, [items.length === 0]);

  const effectiveWidth = contentWidth || viewportWidth || 960;

  const { columns, cardHeight, rowStride, totalHeight, startRow, startIdx, endIdx } =
    useMemo(() => {
      const totalCount = items.length;
      const rawCols = Math.floor((effectiveWidth + gap) / (minItemWidth + gap));
      const cols = Math.max(minColumns, Math.min(maxColumns, rawCols || minColumns));
      const colWidth = Math.max(120, (effectiveWidth - gap * (cols - 1)) / cols);
      const computedCardHeight = itemHeight ?? Math.ceil(colWidth + metaHeight);
      const stride = computedCardHeight + gap;
      const totalRows = Math.ceil(totalCount / cols);
      const fullHeight = totalRows > 0 ? totalRows * stride - gap : 0;

      if (totalCount === 0) {
        return {
          columns: cols,
          cardHeight: computedCardHeight,
          rowStride: stride,
          totalHeight: 0,
          startRow: 0,
          startIdx: 0,
          endIdx: 0,
        };
      }

      const maxScroll = Math.max(0, fullHeight - viewportHeight);
      const clampedTop = Math.max(0, Math.min(scrollTop, maxScroll));
      const visibleStartRow = Math.floor(clampedTop / stride);
      const visibleRows = Math.ceil(viewportHeight / stride) + 1;
      const sRow = Math.max(0, visibleStartRow - overscanRows);
      const eRow = Math.min(totalRows, visibleStartRow + visibleRows + overscanRows);

      return {
        columns: cols,
        cardHeight: computedCardHeight,
        rowStride: stride,
        totalHeight: fullHeight,
        startRow: sRow,
        startIdx: sRow * cols,
        endIdx: Math.min(totalCount, eRow * cols),
      };
    }, [
      items.length,
      effectiveWidth,
      gap,
      minItemWidth,
      minColumns,
      maxColumns,
      itemHeight,
      metaHeight,
      viewportHeight,
      scrollTop,
      overscanRows,
    ]);

  if (items.length === 0) {
    return emptyState ? <>{emptyState}</> : null;
  }

  const resolvedClassName = /\bpb-\d+\b/.test(className)
    ? className
    : `${className} ${hasFloatingBar || abCompareActive ? 'pb-36' : 'pb-24'}`;

  return (
    <div ref={containerRef} onScroll={handleScroll} className={resolvedClassName}>
      <div ref={contentRef} style={{ height: totalHeight, position: 'relative' }}>
        <div
          style={{
            position: 'absolute',
            top: startRow * rowStride,
            left: 0,
            right: 0,
            display: 'grid',
            gridTemplateColumns: `repeat(${columns}, minmax(0, 1fr))`,
            gap: `${gap}px`,
          }}
        >
          {items.slice(startIdx, endIdx).map((item, offset) => {
            const idx = startIdx + offset;
            return (
              <div
                key={getKey(item, idx)}
                style={{ height: cardHeight }}
                className="min-w-0"
              >
                {renderItem(item, idx)}
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
