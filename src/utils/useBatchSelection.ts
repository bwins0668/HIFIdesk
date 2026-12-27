import type React from 'react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';

export interface UseBatchSelectionOptions<T> {
  items: readonly T[];
  getId: (item: T) => string;
  enabled?: boolean;
  /**
   * Optional complete universe of valid entity IDs (before search/filter).
   * Deleted entities missing from `universeIds` are auto-pruned while active
   * search filtering on `items` preserves off-screen selections.
   */
  universeIds?: ReadonlySet<string>;
  /**
   * Optional alias for `universeIds`.
   */
  allKnownIds?: ReadonlySet<string>;
  /**
   * When `true` (default `false`), prunes selected IDs not present in `items`
   * whenever `items` changes. Kept `false` by default so search queries do not
   * wipe existing selections unless explicitly requested.
   */
  pruneMissing?: boolean;
  /**
   * Optional alias flag to prune selected IDs against `items` when `items` changes.
   * Defaults to `false`.
   */
  pruneOnItemsChange?: boolean;
}

export interface UseBatchSelectionResult {
  selectedIds: string[];
  selectedSet: ReadonlySet<string>;
  selectedCount: number;
  allVisibleSelected: boolean;
  someVisibleSelected: boolean;
  toggleItem: (id: string, index?: number, shiftKey?: boolean) => void;
  selectAllVisible: () => void;
  toggleAllVisible: () => void;
  invertVisible: () => void;
  setSelectedIds: React.Dispatch<React.SetStateAction<string[]>>;
  clearSelection: () => void;
  isSelected: (id: string) => boolean;
  pruneTo: (validIds: ReadonlySet<string>) => void;
}

export function useBatchSelection<T>(
  options: UseBatchSelectionOptions<T>,
): UseBatchSelectionResult {
  const {
    items,
    getId,
    enabled = true,
    universeIds,
    allKnownIds,
    pruneMissing = false,
    pruneOnItemsChange = false,
  } = options;

  const [selectedIds, setSelectedIds] = useState<string[]>([]);

  const getIdRef = useRef(getId);
  getIdRef.current = getId;

  const lastAnchorIndexRef = useRef<number | null>(null);
  const lastAnchorIdRef = useRef<string | null>(null);
  const prevEnabledRef = useRef<boolean>(enabled);

  // Build visible ID list and O(1) ID -> first visible index lookup when `items` changes.
  const visibleMeta = useMemo(() => {
    const resolveId = getIdRef.current;
    const ids: string[] = new Array(items.length);
    const idToIndex = new Map<string, number>();

    for (let i = 0; i < items.length; i += 1) {
      const id = resolveId(items[i]);
      ids[i] = id;
      if (!idToIndex.has(id)) {
        idToIndex.set(id, i);
      }
    }

    return { ids, idToIndex };
  }, [items]);

  const visibleMetaRef = useRef(visibleMeta);
  visibleMetaRef.current = visibleMeta;

  // Clear selection cleanly when batch mode transitions from enabled -> disabled.
  useEffect(() => {
    const wasEnabled = prevEnabledRef.current;
    prevEnabledRef.current = enabled;
    if (wasEnabled && !enabled) {
      lastAnchorIndexRef.current = null;
      lastAnchorIdRef.current = null;
      setSelectedIds((prev) => (prev.length === 0 ? prev : []));
    }
  }, [enabled]);

  // Auto-prune deleted items against `universeIds` / `allKnownIds` while preserving search-filtered selections.
  const effectiveUniverse = universeIds ?? allKnownIds;
  useEffect(() => {
    if (!effectiveUniverse) return;
    if (
      lastAnchorIdRef.current !== null &&
      !effectiveUniverse.has(lastAnchorIdRef.current)
    ) {
      lastAnchorIdRef.current = null;
      lastAnchorIndexRef.current = null;
    }
    setSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      let changed = false;
      for (let i = 0; i < prev.length; i += 1) {
        if (!effectiveUniverse.has(prev[i])) {
          changed = true;
          break;
        }
      }
      if (!changed) return prev;
      return prev.filter((id) => effectiveUniverse.has(id));
    });
  }, [effectiveUniverse]);

  // Optional auto-prune against currently visible `items` when explicitly enabled.
  const shouldPruneVisible = pruneMissing || pruneOnItemsChange;
  useEffect(() => {
    if (!shouldPruneVisible) return;
    const { idToIndex } = visibleMeta;
    if (
      lastAnchorIdRef.current !== null &&
      !idToIndex.has(lastAnchorIdRef.current)
    ) {
      lastAnchorIdRef.current = null;
      lastAnchorIndexRef.current = null;
    }
    setSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      let changed = false;
      for (let i = 0; i < prev.length; i += 1) {
        if (!idToIndex.has(prev[i])) {
          changed = true;
          break;
        }
      }
      if (!changed) return prev;
      return prev.filter((id) => idToIndex.has(id));
    });
  }, [shouldPruneVisible, visibleMeta]);

  const selectedSet = useMemo<ReadonlySet<string>>(
    () => new Set(selectedIds),
    [selectedIds],
  );

  const { allVisibleSelected, someVisibleSelected } = useMemo(() => {
    const { ids, idToIndex } = visibleMeta;
    const visibleTotal = ids.length;
    if (visibleTotal === 0 || selectedSet.size === 0) {
      return { allVisibleSelected: false, someVisibleSelected: false };
    }

    let some = false;
    if (selectedSet.size <= visibleTotal) {
      for (const id of selectedSet) {
        if (idToIndex.has(id)) {
          some = true;
          break;
        }
      }
    } else {
      for (let i = 0; i < visibleTotal; i += 1) {
        if (selectedSet.has(ids[i])) {
          some = true;
          break;
        }
      }
    }

    if (!some || selectedSet.size < idToIndex.size) {
      return { allVisibleSelected: false, someVisibleSelected: some };
    }

    let all = true;
    for (let i = 0; i < visibleTotal; i += 1) {
      if (!selectedSet.has(ids[i])) {
        all = false;
        break;
      }
    }

    return { allVisibleSelected: all, someVisibleSelected: true };
  }, [visibleMeta, selectedSet]);

  const toggleItem = useCallback(
    (id: string, index?: number, shiftKey?: boolean) => {
      const { ids, idToIndex } = visibleMetaRef.current;

      let currentIdx = -1;
      if (
        typeof index === 'number' &&
        Number.isInteger(index) &&
        index >= 0 &&
        index < ids.length &&
        ids[index] === id
      ) {
        currentIdx = index;
      } else {
        const mapped = idToIndex.get(id);
        if (mapped !== undefined) {
          currentIdx = mapped;
        } else if (
          typeof index === 'number' &&
          Number.isInteger(index) &&
          index >= 0 &&
          index < ids.length
        ) {
          currentIdx = index;
        }
      }

      let anchorIdx = -1;
      if (shiftKey) {
        const savedIdx = lastAnchorIndexRef.current;
        const savedId = lastAnchorIdRef.current;
        if (
          savedIdx !== null &&
          savedIdx >= 0 &&
          savedIdx < ids.length &&
          (savedId === null || ids[savedIdx] === savedId)
        ) {
          anchorIdx = savedIdx;
        } else if (savedId !== null) {
          const mappedAnchor = idToIndex.get(savedId);
          if (mappedAnchor !== undefined) {
            anchorIdx = mappedAnchor;
          }
        }
      }

      if (shiftKey && anchorIdx >= 0 && currentIdx >= 0) {
        const start = Math.min(anchorIdx, currentIdx);
        const end = Math.max(anchorIdx, currentIdx);

        setSelectedIds((prev) => {
          const existing = new Set(prev);
          let added = false;
          const next = prev.slice();

          for (let i = start; i <= end; i += 1) {
            const rangeId = ids[i];
            if (!existing.has(rangeId)) {
              existing.add(rangeId);
              next.push(rangeId);
              added = true;
            }
          }

          return added ? next : prev;
        });
        return;
      }

      lastAnchorIdRef.current = id;
      lastAnchorIndexRef.current = currentIdx >= 0 ? currentIdx : null;

      setSelectedIds((prev) => {
        const existingIdx = prev.indexOf(id);
        if (existingIdx >= 0) {
          const next = prev.slice();
          next.splice(existingIdx, 1);
          return next;
        }
        return [...prev, id];
      });
    },
    [],
  );

  const selectAllVisible = useCallback(() => {
    const { ids } = visibleMetaRef.current;
    if (ids.length === 0) return;

    setSelectedIds((prev) => {
      if (prev.length === 0) {
        return Array.from(new Set(ids));
      }
      const existing = new Set(prev);
      let added = false;
      const next = prev.slice();
      for (let i = 0; i < ids.length; i += 1) {
        const id = ids[i];
        if (!existing.has(id)) {
          existing.add(id);
          next.push(id);
          added = true;
        }
      }
      return added ? next : prev;
    });
  }, []);

  const toggleAllVisible = useCallback(() => {
    const { ids, idToIndex } = visibleMetaRef.current;
    if (ids.length === 0) return;

    setSelectedIds((prev) => {
      const prevSet = new Set(prev);
      let everyVisibleSelected = prevSet.size >= idToIndex.size;
      if (everyVisibleSelected) {
        for (let i = 0; i < ids.length; i += 1) {
          if (!prevSet.has(ids[i])) {
            everyVisibleSelected = false;
            break;
          }
        }
      }

      if (everyVisibleSelected) {
        if (prev.length === idToIndex.size) {
          lastAnchorIndexRef.current = null;
          lastAnchorIdRef.current = null;
          return [];
        }
        return prev.filter((id) => !idToIndex.has(id));
      }

      const next = prev.slice();
      for (let i = 0; i < ids.length; i += 1) {
        const id = ids[i];
        if (!prevSet.has(id)) {
          prevSet.add(id);
          next.push(id);
        }
      }
      return next;
    });
  }, []);

  const invertVisible = useCallback(() => {
    const { ids, idToIndex } = visibleMetaRef.current;
    if (ids.length === 0) return;

    setSelectedIds((prev) => {
      const prevSet = new Set(prev);
      const preservedOffFilter = prev.filter((id) => !idToIndex.has(id));
      const addedSet = new Set(preservedOffFilter);
      const next = preservedOffFilter.slice();

      for (let i = 0; i < ids.length; i += 1) {
        const id = ids[i];
        if (!prevSet.has(id) && !addedSet.has(id)) {
          addedSet.add(id);
          next.push(id);
        }
      }

      return next;
    });
  }, []);

  const clearSelection = useCallback(() => {
    lastAnchorIndexRef.current = null;
    lastAnchorIdRef.current = null;
    setSelectedIds((prev) => (prev.length === 0 ? prev : []));
  }, []);

  const pruneTo = useCallback((validIds: ReadonlySet<string>) => {
    if (
      lastAnchorIdRef.current !== null &&
      !validIds.has(lastAnchorIdRef.current)
    ) {
      lastAnchorIdRef.current = null;
      lastAnchorIndexRef.current = null;
    }
    setSelectedIds((prev) => {
      if (prev.length === 0) return prev;
      const next = prev.filter((id) => validIds.has(id));
      return next.length === prev.length ? prev : next;
    });
  }, []);

  const isSelected = useCallback(
    (id: string) => selectedSet.has(id),
    [selectedSet],
  );

  return {
    selectedIds,
    selectedSet,
    selectedCount: selectedIds.length,
    allVisibleSelected,
    someVisibleSelected,
    toggleItem,
    selectAllVisible,
    toggleAllVisible,
    invertVisible,
    setSelectedIds,
    clearSelection,
    isSelected,
    pruneTo,
  };
}

export default useBatchSelection;
