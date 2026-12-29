import { useEffect, useMemo, useState } from 'react';
import { isAbortError, studioApi } from '../api';
import { friendlyKindLabel } from '../audience';
import type {
  ExecutiveOverviewResponse,
  PathFinderResponse,
  PortalConcept,
  PortalVendorEntry,
  SearchResultItem,
} from '../types';

export type ManagerRecipeTab = 'paths' | 'vendors' | 'data';

interface PickerSelection {
  iri: string;
  label: string;
}

interface ManagerRecipesDrawerProps {
  overview: ExecutiveOverviewResponse | null;
  overviewLoading: boolean;
  overviewError: string | null;
  initialTab?: ManagerRecipeTab;
  highlightedCount: number;
  onHighlightPathIris: (iris: string[]) => void;
  onClearHighlights: () => void;
  onFocusCapability: (cap: { id: string; label: string }) => void;
  onFocusTarget: (target: {
    id: string;
    label: string;
    kind: string;
    repo_path?: string;
  }) => void;
  onOpenBlastRadius: (target: {
    id: string;
    label: string;
    kind: string;
    repo_path?: string;
  }) => void;
  onClose: () => void;
}

function EndpointSearchPicker({
  label,
  testIdPrefix,
  selection,
  capabilities,
  dataStores,
  onSelect,
}: {
  label: string;
  testIdPrefix: 'path-from' | 'path-to';
  selection: PickerSelection | null;
  capabilities: PortalConcept[];
  dataStores: Array<{ iri: string; name: string; repoPath: string }>;
  onSelect: (sel: PickerSelection | null) => void;
}) {
  const [query, setQuery] = useState(selection?.label ?? '');
  const [results, setResults] = useState<SearchResultItem[]>([]);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    if (selection) {
      setQuery(selection.label);
    }
  }, [selection?.iri, selection?.label]);

  useEffect(() => {
    const trimmed = query.trim();
    if (!trimmed || (selection && trimmed === selection.label)) {
      setResults([]);
      setLoading(false);
      return;
    }

    const controller = new AbortController();
    setLoading(true);
    const timer = setTimeout(() => {
      studioApi
        .searchGraph({ q: trimmed, scope: 'all', limit: 10 }, controller.signal)
        .then((res) => {
          if (!controller.signal.aborted) {
            setResults(res.results);
            setLoading(false);
          }
        })
        .catch((err) => {
          if (!controller.signal.aborted && !isAbortError(err)) {
            setResults([]);
            setLoading(false);
          }
        });
    }, 100);

    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [query, selection]);

  const localQuickSuggestions = useMemo(() => {
    const q = query.trim().toLowerCase();
    const list: Array<{ iri: string; label: string; kindLabel: string }> = [];
    for (const c of capabilities) {
      if (!q || c.pref_label.toLowerCase().includes(q) || c.iri.toLowerCase().includes(q)) {
        list.push({ iri: c.iri, label: c.pref_label, kindLabel: 'Capability' });
      }
    }
    for (const ds of dataStores) {
      if (!q || ds.name.toLowerCase().includes(q) || ds.iri.toLowerCase().includes(q)) {
        list.push({ iri: ds.iri, label: ds.name, kindLabel: 'Database' });
      }
    }
    return list.slice(0, 6);
  }, [query, capabilities, dataStores]);

  return (
    <div className="field-label">
      <span>{label}</span>
      <div className="bind-row">
        <input
          type="search"
          data-testid={`${testIdPrefix}-input`}
          aria-label={label}
          placeholder="Search capability, component, API, or table…"
          value={query}
          onChange={(e) => {
            const val = e.target.value;
            setQuery(val);
            if (!val.trim()) {
              onSelect(null);
            } else if (val.startsWith('urn:grafr:')) {
              onSelect({ iri: val.trim(), label: val.trim() });
            } else if (selection && val !== selection.label) {
              onSelect(null);
            }
          }}
        />
        {selection && (
          <button
            type="button"
            className="c4-btn-secondary"
            onClick={() => {
              setQuery('');
              setResults([]);
              onSelect(null);
            }}
          >
            Clear
          </button>
        )}
      </div>

      {selection && (
        <div className="selected-chip-row">
          <span className="selected-area-chip" data-testid={`${testIdPrefix}-selected`}>
            {selection.label}
          </span>
        </div>
      )}

      {!selection && (
        <div className="picker-results" data-testid={`${testIdPrefix}-suggestions`}>
          {loading && <div className="drawer-muted">Searching…</div>}
          {results.map((item) => (
            <button
              key={item.id}
              type="button"
              className="picker-result-item"
              onClick={() => {
                onSelect({ iri: item.id, label: item.display_name });
                setResults([]);
              }}
            >
              <strong>{item.display_name}</strong>{' '}
              <span className="drawer-muted">
                ({friendlyKindLabel(item.kind, item.entity_kind)})
              </span>
            </button>
          ))}
          {results.length === 0 &&
            localQuickSuggestions.map((s) => (
              <button
                key={s.iri}
                type="button"
                className="picker-result-item"
                onClick={() => {
                  onSelect({ iri: s.iri, label: s.label });
                  setResults([]);
                }}
              >
                <strong>{s.label}</strong>{' '}
                <span className="drawer-muted">({s.kindLabel})</span>
              </button>
            ))}
        </div>
      )}
    </div>
  );
}

export function ManagerRecipesDrawer({
  overview,
  overviewLoading,
  overviewError,
  initialTab = 'paths',
  highlightedCount,
  onHighlightPathIris,
  onClearHighlights,
  onFocusCapability,
  onFocusTarget,
  onOpenBlastRadius,
  onClose,
}: ManagerRecipesDrawerProps) {
  const [activeTab, setActiveTab] = useState<ManagerRecipeTab>(initialTab);

  useEffect(() => {
    setActiveTab(initialTab);
  }, [initialTab]);

  // Recipe 1: Path Finder state
  const [fromSelection, setFromSelection] = useState<PickerSelection | null>(null);
  const [toSelection, setToSelection] = useState<PickerSelection | null>(null);
  const [maxDepth, setMaxDepth] = useState(6);
  const [pathLoading, setPathLoading] = useState(false);
  const [pathError, setPathError] = useState<string | null>(null);
  const [pathResult, setPathResult] = useState<PathFinderResponse | null>(null);

  // Recipe 2: Vendor Footprint state
  const [vendorFilter, setVendorFilter] = useState('');
  const [selectedVendorKey, setSelectedVendorKey] = useState<string | null>(null);

  // Recipe 3: Data Access Matrix state
  const [capabilityFilter, setCapabilityFilter] = useState<string>('all');
  const [dataFilter, setDataFilter] = useState('');

  const capabilities = overview?.capabilities ?? [];
  const dataStores = useMemo(
    () =>
      (overview?.data_access_matrix ?? []).map((d) => ({
        iri: d.data_store_iri,
        name: d.data_store_name,
        repoPath: d.repo_path,
      })),
    [overview?.data_access_matrix],
  );

  async function handleFindPaths() {
    if (!fromSelection || !toSelection) {
      setPathError('Select both a starting point and a destination.');
      return;
    }
    setPathLoading(true);
    setPathError(null);
    try {
      const res = await studioApi.fetchGraphPaths({
        from: fromSelection.iri,
        to: toSelection.iri,
        max_depth: maxDepth,
      });
      setPathResult(res);
      if (res.found && res.highlight_iris.length > 0) {
        onHighlightPathIris(res.highlight_iris);
      } else {
        onClearHighlights();
      }
    } catch (err) {
      setPathError(err instanceof Error ? err.message : 'Failed to trace connection path');
    } finally {
      setPathLoading(false);
    }
  }

  const vendorsByEcosystem = useMemo(() => {
    const q = vendorFilter.trim().toLowerCase();
    const groups = new Map<string, PortalVendorEntry[]>();
    for (const v of overview?.vendor_footprint ?? []) {
      if (
        q &&
        !v.package_name.toLowerCase().includes(q) &&
        !v.ecosystem.toLowerCase().includes(q) &&
        !v.capabilities.some((c) => c.toLowerCase().includes(q))
      ) {
        continue;
      }
      const list = groups.get(v.ecosystem) ?? [];
      list.push(v);
      groups.set(v.ecosystem, list);
    }
    return Array.from(groups.entries()).sort((a, b) => a[0].localeCompare(b[0]));
  }, [overview?.vendor_footprint, vendorFilter]);

  const selectedVendor = useMemo(
    () =>
      (overview?.vendor_footprint ?? []).find((v) => v.package_key === selectedVendorKey) ?? null,
    [overview?.vendor_footprint, selectedVendorKey],
  );

  const dataMatrixCapabilities = useMemo(() => {
    const caps = new Set<string>();
    for (const entry of overview?.data_access_matrix ?? []) {
      for (const c of entry.writer_capabilities) caps.add(c);
      for (const c of entry.reader_capabilities) caps.add(c);
    }
    return Array.from(caps).sort();
  }, [overview?.data_access_matrix]);

  const filteredDataMatrix = useMemo(() => {
    const q = dataFilter.trim().toLowerCase();
    return (overview?.data_access_matrix ?? []).filter((entry) => {
      if (
        capabilityFilter !== 'all' &&
        !entry.writer_capabilities.includes(capabilityFilter) &&
        !entry.reader_capabilities.includes(capabilityFilter)
      ) {
        return false;
      }
      if (
        q &&
        !entry.data_store_name.toLowerCase().includes(q) &&
        !entry.repo_path.toLowerCase().includes(q) &&
        !entry.writers.some((w) => w.display_name.toLowerCase().includes(q)) &&
        !entry.readers.some((r) => r.display_name.toLowerCase().includes(q))
      ) {
        return false;
      }
      return true;
    });
  }, [overview?.data_access_matrix, capabilityFilter, dataFilter]);

  const resolveCapabilityByLabel = (label: string) => {
    const found = capabilities.find(
      (c) => c.pref_label === label || c.iri === label,
    );
    return {
      id: found?.iri ?? `urn:grafr:concept:${label.toLowerCase().replace(/[^a-z0-9]+/g, '-')}`,
      label: found?.pref_label ?? label,
    };
  };

  return (
    <aside
      className="studio-drawer manager-recipes-drawer"
      data-testid="manager-recipes-drawer"
      aria-label="Manager Recipes"
    >
      <div className="drawer-header">
        <h2>Manager Recipes</h2>
        <button type="button" className="c4-btn-secondary" onClick={onClose}>
          Close
        </button>
      </div>

      <div className="recipes-tablist" role="tablist" aria-label="Manager analysis recipes">
        <button
          type="button"
          role="tab"
          data-testid="recipe-tab-paths"
          aria-selected={activeTab === 'paths'}
          className={`inspector-tab ${activeTab === 'paths' ? 'active' : ''}`}
          onClick={() => setActiveTab('paths')}
        >
          Path Finder
        </button>
        <button
          type="button"
          role="tab"
          data-testid="recipe-tab-vendors"
          aria-selected={activeTab === 'vendors'}
          className={`inspector-tab ${activeTab === 'vendors' ? 'active' : ''}`}
          onClick={() => setActiveTab('vendors')}
        >
          Vendor Footprint
        </button>
        <button
          type="button"
          role="tab"
          data-testid="recipe-tab-data"
          aria-selected={activeTab === 'data'}
          className={`inspector-tab ${activeTab === 'data' ? 'active' : ''}`}
          onClick={() => setActiveTab('data')}
        >
          Data Access
        </button>
      </div>

      {overviewLoading && <div className="drawer-muted">Loading architecture inventory…</div>}
      {overviewError && (
        <div className="drawer-error" role="alert">
          {overviewError}
        </div>
      )}

      {activeTab === 'paths' && (
        <div role="tabpanel" aria-label="Path Finder" className="inspector-panel">
          <div className="drawer-section">
            <h3>How does A connect to B?</h3>
            <div className="drawer-muted">
              Trace the shortest verified paths across components, APIs, interfaces, and databases.
            </div>

            <EndpointSearchPicker
              label="From (Start)"
              testIdPrefix="path-from"
              selection={fromSelection}
              capabilities={capabilities}
              dataStores={dataStores}
              onSelect={setFromSelection}
            />

            <EndpointSearchPicker
              label="To (Destination)"
              testIdPrefix="path-to"
              selection={toSelection}
              capabilities={capabilities}
              dataStores={dataStores}
              onSelect={setToSelection}
            />

            <div className="section-head-row">
              <label className="filter-toggle">
                <span>Max hops</span>
                <select
                  aria-label="Max path depth"
                  value={maxDepth}
                  onChange={(e) => setMaxDepth(Number(e.target.value))}
                >
                  <option value={3}>3</option>
                  <option value={4}>4</option>
                  <option value={6}>6</option>
                  <option value={8}>8</option>
                </select>
              </label>

              <div className="button-bar">
                {highlightedCount > 0 && (
                  <button
                    type="button"
                    className="c4-btn-secondary"
                    onClick={onClearHighlights}
                  >
                    Clear Highlight
                  </button>
                )}
                <button
                  type="button"
                  data-testid="find-path-btn"
                  className="c4-btn-primary"
                  disabled={pathLoading || !fromSelection || !toSelection}
                  onClick={() => void handleFindPaths()}
                >
                  {pathLoading ? 'Tracing…' : 'Find Path'}
                </button>
              </div>
            </div>

            {pathError && (
              <div className="drawer-error" role="alert">
                {pathError}
              </div>
            )}
          </div>

          {pathResult && (
            <div className="drawer-section" data-testid="path-finder-results">
              {!pathResult.found ? (
                <div className="drawer-muted">
                  No direct or cross-language connection path found within {pathResult.max_depth}{' '}
                  hops.
                </div>
              ) : (
                <>
                  <div className="section-head-row">
                    <h3>
                      {pathResult.paths.length}{' '}
                      {pathResult.paths.length === 1 ? 'Path Found' : 'Paths Found'}
                    </h3>
                    <button
                      type="button"
                      className="c4-btn-secondary"
                      onClick={() => onHighlightPathIris(pathResult.highlight_iris)}
                    >
                      Highlight on Canvas ({pathResult.highlight_iris.length})
                    </button>
                  </div>

                  {pathResult.paths.map((p, idx) => (
                    <div key={idx} className="op-card" data-testid={`path-result-${idx}`}>
                      <div className="explorer-summary-text">
                        <strong>Path {idx + 1}:</strong> {p.summary}
                      </div>
                      <ol className="compact-list">
                        {p.steps.map((step, sIdx) => (
                          <li key={`${step.source_iri}-${step.target_iri}-${sIdx}`}>
                            <div>{step.plain_explanation}</div>
                            <div className="drawer-muted">
                              <button
                                type="button"
                                className="link-inline-btn"
                                onClick={() =>
                                  onFocusTarget({
                                    id: step.source_iri,
                                    label: step.source_label,
                                    kind: 'code_entity',
                                  })
                                }
                              >
                                {step.source_label}
                              </button>{' '}
                              —[{step.predicate}]→{' '}
                              <button
                                type="button"
                                className="link-inline-btn"
                                onClick={() =>
                                  onFocusTarget({
                                    id: step.target_iri,
                                    label: step.target_label,
                                    kind: 'code_entity',
                                  })
                                }
                              >
                                {step.target_label}
                              </button>
                            </div>
                          </li>
                        ))}
                      </ol>
                    </div>
                  ))}
                </>
              )}
            </div>
          )}
        </div>
      )}

      {activeTab === 'vendors' && (
        <div role="tabpanel" aria-label="Vendor Footprint" className="inspector-panel">
          <div className="drawer-section">
            <h3>Where do we use X?</h3>
            <input
              type="search"
              aria-label="Filter vendors"
              data-testid="vendor-filter-input"
              placeholder="Filter packages (e.g. stripe, axum, sqlx, prisma)…"
              value={vendorFilter}
              onChange={(e) => setVendorFilter(e.target.value)}
            />
          </div>

          {vendorsByEcosystem.length === 0 ? (
            <div className="drawer-section">
              <div className="drawer-muted">
                No external packages or third-party services matched.
              </div>
            </div>
          ) : (
            vendorsByEcosystem.map(([eco, entries]) => (
              <div key={eco} className="drawer-section">
                <h3>
                  {eco} ({entries.length})
                </h3>
                <div className="step-card-list">
                  {entries.map((v) => {
                    const isSelected = selectedVendorKey === v.package_key;
                    return (
                      <div key={v.package_key} className="op-card">
                        <button
                          type="button"
                          className="step-card"
                          data-testid={`vendor-card-${v.package_key}`}
                          aria-expanded={isSelected}
                          onClick={() =>
                            setSelectedVendorKey(isSelected ? null : v.package_key)
                          }
                        >
                          <div className="step-card-head">
                            <strong>{v.package_name}</strong>
                            <span className="c4-kind-pill">
                              {v.modules.length}{' '}
                              {v.modules.length === 1 ? 'component' : 'components'} ·{' '}
                              {v.symbol_count} {v.symbol_count === 1 ? 'symbol' : 'symbols'}
                            </span>
                          </div>
                          {v.capabilities.length > 0 && (
                            <div className="drawer-muted">
                              Capabilities: {v.capabilities.join(', ')}
                            </div>
                          )}
                        </button>

                        {isSelected && (
                          <div
                            className="vendor-detail-body"
                            data-testid={`vendor-detail-${v.package_key}`}
                          >
                            {v.capabilities.length > 0 && (
                              <div>
                                <strong>Affected Capabilities:</strong>
                                <div className="chip-row" style={{ marginTop: 4 }}>
                                  {v.capabilities.map((capLabel) => (
                                    <button
                                      key={capLabel}
                                      type="button"
                                      className="c4-btn-secondary"
                                      onClick={() =>
                                        onFocusCapability(resolveCapabilityByLabel(capLabel))
                                      }
                                    >
                                      {capLabel}
                                    </button>
                                  ))}
                                </div>
                              </div>
                            )}

                            <div>
                              <strong>Dependent Components ({v.modules.length}):</strong>
                              {v.modules.length === 0 ? (
                                <div className="drawer-muted">
                                  Declared in manifest with no direct symbol call sites.
                                </div>
                              ) : (
                                <ul className="compact-list" style={{ marginTop: 4 }}>
                                  {v.modules.map((modPath) => {
                                    const modIri = `urn:grafr:entity:${modPath}`;
                                    return (
                                      <li key={modPath} className="binding-inline">
                                        <code>{modPath}</code>
                                        <span className="button-bar">
                                          <button
                                            type="button"
                                            className="c4-btn-secondary"
                                            onClick={() =>
                                              onFocusTarget({
                                                id: modIri,
                                                label: modPath,
                                                kind: 'module',
                                                repo_path: modPath,
                                              })
                                            }
                                          >
                                            Focus
                                          </button>
                                          <button
                                            type="button"
                                            className="c4-btn-secondary"
                                            onClick={() =>
                                              onOpenBlastRadius({
                                                id: modIri,
                                                label: modPath,
                                                kind: 'module',
                                                repo_path: modPath,
                                              })
                                            }
                                          >
                                            Blast Radius
                                          </button>
                                        </span>
                                      </li>
                                    );
                                  })}
                                </ul>
                              )}
                            </div>
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              </div>
            ))
          )}

          {selectedVendor && selectedVendor.modules.length === 0 && (
            <div className="drawer-muted" style={{ padding: '0 4px' }}>
              Tip: Select any component above to inspect its Blast Radius.
            </div>
          )}
        </div>
      )}

      {activeTab === 'data' && (
        <div role="tabpanel" aria-label="Data Access Matrix" className="inspector-panel">
          <div className="drawer-section">
            <h3>Who reads vs writes each database/table?</h3>
            <input
              type="search"
              aria-label="Filter data stores"
              data-testid="data-matrix-filter-input"
              placeholder="Filter table, file, reader, or writer…"
              value={dataFilter}
              onChange={(e) => setDataFilter(e.target.value)}
            />
            {dataMatrixCapabilities.length > 0 && (
              <label className="field-label">
                <span>Filter by Capability</span>
                <select
                  aria-label="Filter by capability"
                  value={capabilityFilter}
                  onChange={(e) => setCapabilityFilter(e.target.value)}
                >
                  <option value="all">All Capabilities</option>
                  {dataMatrixCapabilities.map((c) => (
                    <option key={c} value={c}>
                      {c}
                    </option>
                  ))}
                </select>
              </label>
            )}
          </div>

          {filteredDataMatrix.length === 0 ? (
            <div className="drawer-section">
              <div className="drawer-muted">No DataStores matched the current filter.</div>
            </div>
          ) : (
            filteredDataMatrix.map((entry) => (
              <div
                key={entry.data_store_iri}
                className="drawer-section"
                data-testid={`data-store-card-${entry.data_store_name}`}
              >
                <div className="section-head-row">
                  <button
                    type="button"
                    className="link-inline-btn"
                    onClick={() =>
                      onFocusTarget({
                        id: entry.data_store_iri,
                        label: entry.data_store_name,
                        kind: 'data_store',
                        repo_path: entry.repo_path,
                      })
                    }
                  >
                    <strong>{entry.data_store_name}</strong>
                  </button>
                  {entry.multi_writer && (
                    <span
                      className="c4-badge c4-badge-drifted"
                      data-testid="multi-writer-badge"
                    >
                      Multi-Writer Shared-Table Risk
                    </span>
                  )}
                </div>

                <div className="drawer-muted">{entry.repo_path}</div>

                <div>
                  <strong>Writers ({entry.writers.length})</strong>
                  {entry.writers.length === 0 ? (
                    <div className="drawer-muted">No direct writers detected.</div>
                  ) : (
                    <ul className="compact-list" style={{ marginTop: 4 }}>
                      {entry.writers.map((w) => (
                        <li key={`w-${w.entity_iri}`} className="binding-inline">
                          <span>
                            <button
                              type="button"
                              className="link-inline-btn"
                              onClick={() =>
                                onFocusTarget({
                                  id: w.entity_iri,
                                  label: w.display_name,
                                  kind: 'callable',
                                  repo_path: w.repo_path,
                                })
                              }
                            >
                              {w.display_name}
                            </button>{' '}
                            <span className="drawer-muted">({w.capability_label})</span>
                          </span>
                          <span className="c4-kind-pill">WRITE</span>
                        </li>
                      ))}
                    </ul>
                  )}
                </div>

                <div>
                  <strong>Readers ({entry.readers.length})</strong>
                  {entry.readers.length === 0 ? (
                    <div className="drawer-muted">No direct readers detected.</div>
                  ) : (
                    <ul className="compact-list" style={{ marginTop: 4 }}>
                      {entry.readers.map((r) => (
                        <li key={`r-${r.entity_iri}`} className="binding-inline">
                          <span>
                            <button
                              type="button"
                              className="link-inline-btn"
                              onClick={() =>
                                onFocusTarget({
                                  id: r.entity_iri,
                                  label: r.display_name,
                                  kind: 'callable',
                                  repo_path: r.repo_path,
                                })
                              }
                            >
                              {r.display_name}
                            </button>{' '}
                            <span className="drawer-muted">({r.capability_label})</span>
                          </span>
                          <span className="c4-kind-pill">READ</span>
                        </li>
                      ))}
                    </ul>
                  )}
                </div>
              </div>
            ))
          )}
        </div>
      )}
    </aside>
  );
}
