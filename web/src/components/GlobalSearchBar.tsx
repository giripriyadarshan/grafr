import { useEffect, useMemo, useRef, useState } from 'react';
import { isAbortError, studioApi } from '../api';
import { friendlyKindLabel } from '../audience';
import type { SearchResultItem } from '../types';

interface GlobalSearchBarProps {
  onSelectResult: (item: SearchResultItem) => void;
  includeTests?: boolean;
}

interface SearchGroup {
  key: string;
  title: string;
  items: SearchResultItem[];
}

export function GlobalSearchBar({
  onSelectResult,
  includeTests = false,
}: GlobalSearchBarProps) {
  const [query, setQuery] = useState('');
  const [results, setResults] = useState<SearchResultItem[]>([]);
  const [totalMatches, setTotalMatches] = useState(0);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const containerRef = useRef<HTMLDivElement | null>(null);
  const skipNextFetchRef = useRef(false);

  useEffect(() => {
    function handleDocumentMouseDown(ev: MouseEvent) {
      if (containerRef.current && !containerRef.current.contains(ev.target as Node)) {
        setOpen(false);
      }
    }
    document.addEventListener('mousedown', handleDocumentMouseDown);
    return () => document.removeEventListener('mousedown', handleDocumentMouseDown);
  }, []);

  useEffect(() => {
    const trimmed = query.trim();
    if (skipNextFetchRef.current) {
      skipNextFetchRef.current = false;
      return;
    }
    if (!trimmed) {
      setResults([]);
      setTotalMatches(0);
      setError(null);
      setLoading(false);
      return;
    }

    const controller = new AbortController();
    setLoading(true);
    setError(null);
    setOpen(true);

    const timer = setTimeout(() => {
      studioApi
        .searchGraph(
          { q: trimmed, scope: 'all', limit: 25, include_tests: includeTests },
          controller.signal,
        )
        .then((res) => {
          if (controller.signal.aborted) return;
          setResults(res.results);
          setTotalMatches(res.total_matches);
          setLoading(false);
        })
        .catch((err) => {
          if (controller.signal.aborted || isAbortError(err)) return;
          setError(err instanceof Error ? err.message : 'Search failed');
          setResults([]);
          setTotalMatches(0);
          setLoading(false);
        });
    }, 200);

    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [query, includeTests]);

  const groups = useMemo<SearchGroup[]>(() => {
    const capabilities: SearchResultItem[] = [];
    const components: SearchResultItem[] = [];
    const symbols: SearchResultItem[] = [];
    for (const item of results) {
      if (item.navigation_level === 1) {
        capabilities.push(item);
      } else if (item.navigation_level === 2) {
        components.push(item);
      } else {
        symbols.push(item);
      }
    }
    const list: SearchGroup[] = [];
    if (capabilities.length > 0) {
      list.push({ key: 'capabilities', title: 'Capabilities', items: capabilities });
    }
    if (components.length > 0) {
      list.push({ key: 'components', title: 'Components', items: components });
    }
    if (symbols.length > 0) {
      list.push({ key: 'symbols', title: 'Functions & APIs', items: symbols });
    }
    return list;
  }, [results]);

  function handleSelect(item: SearchResultItem) {
    skipNextFetchRef.current = true;
    setQuery(item.display_name);
    setOpen(false);
    onSelectResult(item);
  }

  return (
    <div className="global-search-container" ref={containerRef}>
      <input
        type="search"
        className="global-search-input"
        data-testid="global-search-input"
        aria-label="Search capabilities, components, or functions"
        placeholder="Search capabilities, components, or functions…"
        value={query}
        onFocus={() => {
          if (query.trim().length > 0) {
            setOpen(true);
          }
        }}
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Escape') {
            setOpen(false);
          }
        }}
      />

      {open && query.trim().length > 0 && (
        <div
          className="global-search-dropdown"
          data-testid="global-search-results"
          role="listbox"
          aria-label="Search results"
        >
          {loading && <div className="search-state-msg">Searching…</div>}
          {!loading && error && (
            <div className="search-state-msg search-error" role="alert">
              {error}
            </div>
          )}
          {!loading && !error && results.length === 0 && (
            <div className="search-state-msg">No matches for &ldquo;{query.trim()}&rdquo;.</div>
          )}
          {!loading && !error && groups.length > 0 && (
            <>
              <div className="search-meta">
                Showing {results.length} of {totalMatches}{' '}
                {totalMatches === 1 ? 'match' : 'matches'}
              </div>
              {groups.map((group) => (
                <div key={group.key} className="search-group">
                  <div className="search-group-title">{group.title}</div>
                  {group.items.map((item) => (
                    <button
                      key={item.id}
                      type="button"
                      className="search-result-item"
                      role="option"
                      aria-selected="false"
                      onClick={() => handleSelect(item)}
                    >
                      <div className="search-result-head">
                        <span className="search-result-title">{item.display_name}</span>
                        <span className="c4-kind-pill">
                          {friendlyKindLabel(item.kind, item.entity_kind)}
                        </span>
                      </div>
                      {item.summary && (
                        <div className="search-result-summary">{item.summary}</div>
                      )}
                      <div className="search-result-meta">
                        <span>{item.match_reason}</span>
                        {item.parent_concept_label && (
                          <span> · {item.parent_concept_label}</span>
                        )}
                        {item.parent_module_label && (
                          <span> · {item.parent_module_label}</span>
                        )}
                      </div>
                    </button>
                  ))}
                </div>
              ))}
            </>
          )}
        </div>
      )}
    </div>
  );
}
