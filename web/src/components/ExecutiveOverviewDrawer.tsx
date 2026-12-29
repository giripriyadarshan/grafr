import { friendlyBadgeLabel } from '../audience';
import type { ExecutiveOverviewResponse, PortalConcept } from '../types';

interface ExecutiveOverviewDrawerProps {
  overview: ExecutiveOverviewResponse | null;
  loading: boolean;
  error: string | null;
  isStaticPortal?: boolean;
  onSelectCapability: (cap: PortalConcept) => void;
  onOpenRecipes: (tab?: 'paths' | 'vendors' | 'data') => void;
  onRefresh?: () => void;
  onClose: () => void;
}

export function ExecutiveOverviewDrawer({
  overview,
  loading,
  error,
  isStaticPortal = false,
  onSelectCapability,
  onOpenRecipes,
  onRefresh,
  onClose,
}: ExecutiveOverviewDrawerProps) {
  const summary = overview?.executive_summary;
  const languages = summary
    ? Object.entries(summary.language_breakdown).sort(
        (a, b) => b[1] - a[1] || a[0].localeCompare(b[0]),
      )
    : [];

  const curationTotal = summary
    ? summary.curation_coverage.curated +
      summary.curation_coverage.inferred +
      summary.curation_coverage.unmapped
    : 0;
  const curatedPct =
    curationTotal > 0 && summary
      ? Math.round((summary.curation_coverage.curated * 100) / curationTotal)
      : 0;
  const inferredPct =
    curationTotal > 0 && summary
      ? Math.round((summary.curation_coverage.inferred * 100) / curationTotal)
      : 0;
  const unmappedPct = Math.max(0, 100 - curatedPct - inferredPct);

  return (
    <aside
      className="studio-drawer executive-overview-drawer"
      data-testid="executive-overview-drawer"
      aria-label="Executive System Overview"
    >
      <div className="drawer-header">
        <h2>System Overview</h2>
        <div className="button-bar">
          {!isStaticPortal && onRefresh && (
            <button
              type="button"
              className="c4-btn-secondary"
              disabled={loading}
              onClick={onRefresh}
            >
              Refresh
            </button>
          )}
          <button type="button" className="c4-btn-secondary" onClick={onClose}>
            Close
          </button>
        </div>
      </div>

      {loading && <div className="drawer-muted">Loading system briefing…</div>}
      {error && (
        <div className="drawer-error" role="alert">
          {error}
        </div>
      )}

      {overview && summary && (
        <>
          <div className="drawer-section" data-testid="overview-briefing-summary">
            <div className="section-head-row">
              <h3>{summary.repo_name}</h3>
              <span className="scope-pill">Commit {summary.commit_sha}</span>
            </div>
            <p className="explorer-summary-text">
              This repository spans <strong>{summary.total_capabilities}</strong> business{' '}
              {summary.total_capabilities === 1 ? 'capability' : 'capabilities'},{' '}
              <strong>{summary.total_modules}</strong> components,{' '}
              <strong>{summary.total_endpoints}</strong> API endpoints, and{' '}
              <strong>{summary.total_datastores}</strong> data stores.
            </p>
            <div className="overview-kpi-grid">
              <div className="overview-kpi-card">
                <span className="overview-kpi-value">{summary.total_capabilities}</span>
                <span className="overview-kpi-label">Capabilities</span>
              </div>
              <div className="overview-kpi-card">
                <span className="overview-kpi-value">{summary.total_modules}</span>
                <span className="overview-kpi-label">Components</span>
              </div>
              <div className="overview-kpi-card">
                <span className="overview-kpi-value">{summary.total_endpoints}</span>
                <span className="overview-kpi-label">API Endpoints</span>
              </div>
              <div className="overview-kpi-card">
                <span className="overview-kpi-value">{summary.total_datastores}</span>
                <span className="overview-kpi-label">Data Stores</span>
              </div>
            </div>
            <div className="button-bar">
              <button
                type="button"
                className="c4-btn-secondary"
                onClick={() => onOpenRecipes('paths')}
              >
                Path Finder
              </button>
              <button
                type="button"
                className="c4-btn-secondary"
                onClick={() => onOpenRecipes('vendors')}
              >
                Vendors ({overview.vendor_footprint.length})
              </button>
              <button
                type="button"
                className="c4-btn-secondary"
                onClick={() => onOpenRecipes('data')}
              >
                Data Access ({overview.data_access_matrix.length})
              </button>
            </div>
          </div>

          <div className="drawer-section" data-testid="overview-languages">
            <h3>Language &amp; Polyglot Stack</h3>
            {languages.length === 0 ? (
              <div className="drawer-muted">No language items indexed yet.</div>
            ) : (
              <div className="chip-row">
                {languages.map(([lang, count]) => (
                  <span key={lang} className="lang-stack-pill">
                    <strong>{lang}</strong> · {count}
                  </span>
                ))}
              </div>
            )}
          </div>

          <div className="drawer-section" data-testid="overview-curation-meter">
            <div className="section-head-row">
              <h3>Curation &amp; Documentation Coverage</h3>
              <span className="summary-source-pill">{curatedPct}% Verified</span>
            </div>
            <div
              className="coverage-meter-bar"
              role="img"
              aria-label={`Curation coverage: ${summary.curation_coverage.curated} verified, ${summary.curation_coverage.inferred} AI draft, ${summary.curation_coverage.unmapped} unmapped`}
            >
              {summary.curation_coverage.curated > 0 && (
                <div
                  className="coverage-seg-curated"
                  style={{ width: `${curatedPct}%` }}
                  title={`Verified: ${summary.curation_coverage.curated}`}
                />
              )}
              {summary.curation_coverage.inferred > 0 && (
                <div
                  className="coverage-seg-inferred"
                  style={{ width: `${inferredPct}%` }}
                  title={`AI Draft: ${summary.curation_coverage.inferred}`}
                />
              )}
              {summary.curation_coverage.unmapped > 0 && (
                <div
                  className="coverage-seg-unmapped"
                  style={{ width: `${unmappedPct}%` }}
                  title={`Unmapped: ${summary.curation_coverage.unmapped}`}
                />
              )}
            </div>
            <div className="coverage-legend">
              <span className="c4-badge c4-badge-curated">
                Verified: {summary.curation_coverage.curated}
              </span>
              <span className="c4-badge c4-badge-inferred">
                AI Draft: {summary.curation_coverage.inferred}
              </span>
              <span className="items-pill">
                Unmapped: {summary.curation_coverage.unmapped}
              </span>
            </div>
          </div>

          <div className="drawer-section" data-testid="overview-health-signals">
            <h3>Guardrails, Tests &amp; Static Precision</h3>
            <div className="scorecard-grid">
              <div className="scorecard-row">
                <strong>Guardrails Status:</strong>
                <span
                  className={`c4-badge ${
                    summary.shacl_violation_count === 0
                      ? 'c4-badge-curated'
                      : 'c4-badge-gate_failed'
                  }`}
                >
                  {summary.guardrail_count} rules ·{' '}
                  {summary.shacl_violation_count === 0
                    ? '0 violations'
                    : `${summary.shacl_violation_count} violations`}
                </span>
              </div>
              <div className="scorecard-row">
                <strong>Test Traceability:</strong>
                <span
                  className={`test-traceability-pill ${
                    summary.test_traceability.endpoints_with_tests > 0
                      ? 'covered'
                      : 'uncovered'
                  }`}
                  data-testid="overview-test-traceability"
                >
                  {summary.test_traceability.endpoints_with_tests} /{' '}
                  {summary.test_traceability.total_endpoints} endpoints verified (
                  {summary.test_traceability.coverage_percentage}%)
                </span>
              </div>
              <div className="scorecard-row">
                <strong>Edge Confidence:</strong>
                <span className="c4-badge c4-badge-curated" data-testid="overview-edge-confidence">
                  {summary.edge_confidence.resolved_percentage}% Resolved (
                  {summary.edge_confidence.resolved_edges_in_slice} resolved,{' '}
                  {summary.edge_confidence.heuristic_edges_in_slice} heuristic)
                </span>
              </div>
            </div>
          </div>

          <div className="drawer-section" data-testid="overview-capabilities-list">
            <h3>Business Capabilities ({overview.capabilities.length})</h3>
            {overview.capabilities.length === 0 ? (
              <div className="drawer-muted">
                No Business Capabilities curated yet. Explore components directly on the map.
              </div>
            ) : (
              <div className="step-card-list">
                {overview.capabilities.map((cap) => (
                  <button
                    key={cap.iri}
                    type="button"
                    className="step-card capability-overview-card"
                    data-testid={`overview-capability-${cap.iri}`}
                    onClick={() => onSelectCapability(cap)}
                  >
                    <div className="step-card-head">
                      <strong>{cap.pref_label}</strong>
                      <span className="c4-kind-pill">
                        {cap.member_module_count}{' '}
                        {cap.member_module_count === 1 ? 'component' : 'components'} ·{' '}
                        {cap.member_entity_count}{' '}
                        {cap.member_entity_count === 1 ? 'item' : 'items'}
                      </span>
                    </div>
                    {(cap.definition || cap.summary) && (
                      <div className="step-card-summary">{cap.definition ?? cap.summary}</div>
                    )}
                    <div className="chip-row">
                      {cap.badges.map((b) => (
                        <span key={b} className={`c4-badge c4-badge-${b}`}>
                          {friendlyBadgeLabel(b)}
                        </span>
                      ))}
                      {cap.linked_test_count > 0 && (
                        <span className="test-traceability-pill covered">
                          {cap.linked_test_count} tests
                        </span>
                      )}
                    </div>
                  </button>
                ))}
              </div>
            )}
          </div>
        </>
      )}
    </aside>
  );
}
