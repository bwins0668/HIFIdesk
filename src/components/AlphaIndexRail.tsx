import React, { useCallback, useEffect, useRef, useState } from 'react';
import { ALPHA_BUCKETS, type AlphaBucket } from '../utils/alphaIndex';

export interface AlphaIndexRailProps {
  activeBuckets: ReadonlySet<string>;
  currentBucket?: string | null;
  onSelectBucket: (bucket: AlphaBucket) => void;
  className?: string;
}

interface ScrubState {
  bucket: AlphaBucket;
  loupeTop: number;
}

const LOUPE_HALF_SIZE_PX = 18;

const AlphaIndexRailInner: React.FC<AlphaIndexRailProps> = ({
  activeBuckets,
  currentBucket = null,
  onSelectBucket,
  className,
}) => {
  const railRef = useRef<HTMLDivElement | null>(null);
  const itemsRef = useRef<HTMLDivElement | null>(null);
  const isScrubbingRef = useRef(false);
  const activePointerIdRef = useRef<number | null>(null);
  const lastEmittedBucketRef = useRef<AlphaBucket | null>(null);
  const suppressClickRef = useRef(false);
  const suppressClickTimerRef = useRef<number | null>(null);

  const [scrubState, setScrubState] = useState<ScrubState | null>(null);

  useEffect(() => {
    return () => {
      if (suppressClickTimerRef.current !== null) {
        window.clearTimeout(suppressClickTimerRef.current);
        suppressClickTimerRef.current = null;
      }
    };
  }, []);

  const resolveBucketAtY = useCallback((clientY: number): ScrubState | null => {
    const itemsEl = itemsRef.current;
    const railEl = railRef.current;
    if (!itemsEl || !railEl) return null;

    const itemsRect = itemsEl.getBoundingClientRect();
    const railRect = railEl.getBoundingClientRect();
    if (itemsRect.height <= 0 || railRect.height <= 0) return null;

    const count = ALPHA_BUCKETS.length;
    const ratio = (clientY - itemsRect.top) / itemsRect.height;
    const clampedIndex = Math.max(0, Math.min(count - 1, Math.floor(ratio * count)));
    const bucket = ALPHA_BUCKETS[clampedIndex];
    if (!bucket) return null;

    const rawCenterY =
      itemsRect.top - railRect.top + ((clampedIndex + 0.5) / count) * itemsRect.height;
    const minTop = Math.min(LOUPE_HALF_SIZE_PX, railRect.height / 2);
    const maxTop = Math.max(minTop, railRect.height - LOUPE_HALF_SIZE_PX);
    const loupeTop = Math.max(minTop, Math.min(maxTop, rawCenterY));

    return { bucket, loupeTop };
  }, []);

  const selectBucketFromY = useCallback(
    (clientY: number, forceEmit: boolean) => {
      const hit = resolveBucketAtY(clientY);
      if (!hit || !activeBuckets.has(hit.bucket)) return;

      setScrubState((prev) =>
        prev && prev.bucket === hit.bucket && Math.abs(prev.loupeTop - hit.loupeTop) < 0.5
          ? prev
          : hit,
      );

      if (forceEmit || lastEmittedBucketRef.current !== hit.bucket) {
        lastEmittedBucketRef.current = hit.bucket;
        onSelectBucket(hit.bucket);
      }
    },
    [activeBuckets, onSelectBucket, resolveBucketAtY],
  );

  const handlePointerDown = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (e.button !== 0) return;

      e.preventDefault();
      isScrubbingRef.current = true;
      activePointerIdRef.current = e.pointerId;
      lastEmittedBucketRef.current = null;
      suppressClickRef.current = true;

      if (suppressClickTimerRef.current !== null) {
        window.clearTimeout(suppressClickTimerRef.current);
        suppressClickTimerRef.current = null;
      }

      if (typeof e.currentTarget.setPointerCapture === 'function') {
        try {
          e.currentTarget.setPointerCapture(e.pointerId);
        } catch {
          // Ignore synthetic pointer events that cannot be captured.
        }
      }

      selectBucketFromY(e.clientY, true);
    },
    [selectBucketFromY],
  );

  const handlePointerMove = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (!isScrubbingRef.current) return;
      if (activePointerIdRef.current !== null && e.pointerId !== activePointerIdRef.current) {
        return;
      }

      selectBucketFromY(e.clientY, false);
    },
    [selectBucketFromY],
  );

  const handlePointerEnd = useCallback((e: React.PointerEvent<HTMLDivElement>) => {
    if (!isScrubbingRef.current) return;
    if (activePointerIdRef.current !== null && e.pointerId !== activePointerIdRef.current) {
      return;
    }

    if (
      typeof e.currentTarget.hasPointerCapture === 'function' &&
      typeof e.currentTarget.releasePointerCapture === 'function'
    ) {
      try {
        if (e.currentTarget.hasPointerCapture(e.pointerId)) {
          e.currentTarget.releasePointerCapture(e.pointerId);
        }
      } catch {
        // Ignore if capture was already released.
      }
    }

    isScrubbingRef.current = false;
    activePointerIdRef.current = null;
    lastEmittedBucketRef.current = null;
    setScrubState(null);

    if (suppressClickTimerRef.current !== null) {
      window.clearTimeout(suppressClickTimerRef.current);
    }
    suppressClickTimerRef.current = window.setTimeout(() => {
      suppressClickRef.current = false;
      suppressClickTimerRef.current = null;
    }, 0);
  }, []);

  const handleBucketClick = useCallback(
    (bucket: AlphaBucket) => {
      if (suppressClickRef.current) {
        suppressClickRef.current = false;
        return;
      }
      if (!activeBuckets.has(bucket)) return;
      onSelectBucket(bucket);
    },
    [activeBuckets, onSelectBucket],
  );

  return (
    <nav aria-label="字母快速索引" className={className}>
      <div ref={railRef} className="relative">
        {scrubState && (
          <div
            aria-hidden="true"
            style={{ top: scrubState.loupeTop }}
            className="pointer-events-none absolute right-7 -translate-y-1/2 w-9 h-9 rounded-lg bg-[#161920] border border-[#D4A853]/35 text-[#D4A853] shadow-popover flex items-center justify-center font-mono text-[15px] font-semibold leading-none tabular-nums select-none"
          >
            {scrubState.bucket}
          </div>
        )}

        <div
          onPointerDown={handlePointerDown}
          onPointerMove={handlePointerMove}
          onPointerUp={handlePointerEnd}
          onPointerCancel={handlePointerEnd}
          onLostPointerCapture={handlePointerEnd}
          className="w-5 bg-[#121419]/[0.92] border border-white/[0.07] rounded-full py-1.5 backdrop-blur-md shadow-panel select-none touch-none flex flex-col items-center"
        >
          <div ref={itemsRef} className="w-full flex flex-col items-center">
            {ALPHA_BUCKETS.map((bucket) => {
              const isPopulated = activeBuckets.has(bucket);
              const isHighlighted =
                isPopulated &&
                (scrubState !== null ? scrubState.bucket === bucket : currentBucket === bucket);

              return (
                <button
                  key={bucket}
                  type="button"
                  data-bucket={bucket}
                  tabIndex={isPopulated ? 0 : -1}
                  aria-disabled={!isPopulated || undefined}
                  aria-current={isHighlighted ? 'location' : undefined}
                  aria-label={isPopulated ? `跳至 ${bucket}` : `${bucket}（无项目）`}
                  onClick={() => handleBucketClick(bucket)}
                  className={`w-full h-[15px] flex items-center justify-center text-[11px] font-mono leading-none tabular-nums transition-colors duration-100 focus:outline-none focus-visible:text-[#D4A853] ${
                    !isPopulated
                      ? 'text-[#636978]/30 cursor-default'
                      : isHighlighted
                        ? 'text-[#D4A853] font-semibold cursor-pointer'
                        : 'text-[#9BA1AE] hover:text-[#ECEEF2] cursor-pointer'
                  }`}
                >
                  {bucket}
                </button>
              );
            })}
          </div>
        </div>
      </div>
    </nav>
  );
};

export const AlphaIndexRail: React.FC<AlphaIndexRailProps> = React.memo(AlphaIndexRailInner);
AlphaIndexRail.displayName = 'AlphaIndexRail';
