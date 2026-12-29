import {
  formatViolationFallback,
  friendlyEndpointLabel,
  friendlyPlanOpLabel,
  sanitizeGrafrText,
} from '../audience';
import type {
  ArchitectureDiffReport,
  FriendlyViolation,
  ReconciliationPlanReport,
  VerificationMode,
  VerificationReport,
} from '../types';

interface ReviewDiffDrawerProps {
  diff: ArchitectureDiffReport | null;
  loading: boolean;
  error: string | null;
  plan: ReconciliationPlanReport | null;
  lastVerification: VerificationReport | null;
  busy?: boolean;
  onRefresh: () => void;
  onRunVerify: (mode?: VerificationMode) => Promise<void>;
  onCompletePlan: () => Promise<void>;
  onClose: () => void;
}

export function ReviewDiffDrawer({
  diff,
  loading,
  error,
  plan,
  lastVerification,
  busy = false,
  onRefresh,
  onRunVerify,
  onCompletePlan,
  onClose,
}: ReviewDiffDrawerProps) {
  const allPlanOps = plan
    ? [...plan.unsatisfied_operations, ...plan.satisfied_operations]
    : [];

  const scopeFencePassed =
    (diff ? diff.out_of_scope_paths.length === 0 : true) &&
    (lastVerification?.scope_fence_passed ?? true);

  const shaclViolations: FriendlyViolation[] =
    lastVerification?.friendly_violations && lastVerification.friendly_violations.length > 0
      ? lastVerification.friendly_violations
      : plan?.friendly_violations && plan.friendly_violations.length > 0
        ? plan.friendly_violations
        : (lastVerification?.semantic_gate.violations ?? []).map(formatViolationFallback);

  return (
    <aside className="studio-drawer review-diff-drawer" data-testid="review-diff-drawer">
      <div className="drawer-header">
        <h2>Review Changes vs. HEAD</h2>
        <div className="button-bar">
          <button
            type="button"
            className="c4-btn-secondary"
            disabled={loading}
            onClick={onRefresh}
          >
            Refresh Diff
          </button>
          <button type="button" className="c4-btn-secondary" onClick={onClose}>
            Close
          </button>
        </div>
      </div>

      {loading && <div className="drawer-muted">Comparing working tree against HEAD…</div>}
      {error && (
        <div className="drawer-error" role="alert">
          {error}
        </div>
      )}

      {diff && (
        <div className="drawer-section" data-testid="review-diff-summary">
          <h3>Architectural Diff Summary</h3>
          <div className="diff-summary-pills">
            <span className="c4-diff-pill c4-diff-pill-added">
              +{diff.summary.added_entity_count} Added
            </span>
            <span className="c4-diff-pill c4-diff-pill-interface_changed">
              ~{diff.summary.interface_changed_count} Interface Changed
            </span>
            <span className="c4-diff-pill c4-diff-pill-removed">
              -{diff.summary.removed_entity_count} Removed
            </span>
            <span className="c4-diff-pill c4-diff-pill-out_of_scope">
              !{diff.summary.out_of_scope_count} Out of Scope
            </span>
          </div>
          {diff.affected_capabilities.length > 0 && (
            <div className="kv-row">
              <strong>Capabilities Touched:</strong>
              <span>{diff.affected_capabilities.join(', ')}</span>
            </div>
          )}
        </div>
      )}

      <div className="drawer-section" data-testid="plan-vs-reality-scorecard">
        <h3>Plan-vs-Reality Scorecard</h3>

        <div className="scorecard-grid">
          <div className="scorecard-row">
            <strong>Change Plan:</strong>
            <span
              className={`c4-badge ${
                !plan?.active || plan.all_satisfied
                  ? 'c4-badge-curated'
                  : 'c4-badge-pending_change'
              }`}
            >
              {plan?.active
                ? `${plan.satisfied_count}/${plan.total_operations} Satisfied`
                : 'No Active Plan'}
            </span>
          </div>

          <div className="scorecard-row">
            <strong>Scope Fence:</strong>
            <span
              className={`c4-badge ${
                scopeFencePassed ? 'c4-badge-curated' : 'c4-badge-gate_failed'
              }`}
            >
              {scopeFencePassed
                ? 'In Scope'
                : `${diff?.out_of_scope_paths.length ?? 1} Out of Scope`}
            </span>
          </div>

          <div className="scorecard-row">
            <strong>SHACL Guardrails:</strong>
            <span
              className={`c4-badge ${
                shaclViolations.length === 0 ? 'c4-badge-curated' : 'c4-badge-gate_failed'
              }`}
            >
              {shaclViolations.length === 0
                ? 'Passing (0 issues)'
                : `${shaclViolations.length} Violation(s)`}
            </span>
          </div>

          <div className="scorecard-row">
            <strong>Behavioral Gate:</strong>
            <span
              className={`c4-badge ${
                lastVerification
                  ? lastVerification.behavioral_gate.passed
                    ? 'c4-badge-curated'
                    : 'c4-badge-gate_failed'
                  : 'c4-badge-inferred'
              }`}
            >
              {lastVerification
                ? lastVerification.behavioral_gate.passed
                  ? 'Passed'
                  : `Failed (${lastVerification.behavioral_gate.trust_status})`
                : 'Not Run Yet'}
            </span>
          </div>
        </div>

        {allPlanOps.length > 0 && (
          <ul className="op-list">
            {allPlanOps.map((op) => (
              <li key={op.operation_iri} className="op-card">
                <div className="op-card-header">
                  <span
                    className={`c4-badge ${
                      op.satisfied ? 'c4-badge-curated' : 'c4-badge-pending_change'
                    }`}
                  >
                    {friendlyPlanOpLabel(op.kind)} · {op.satisfied ? 'Done' : 'Pending'}
                  </span>
                  {op.intent_verification_quality && (
                    <span className="items-pill">{op.intent_verification_quality}</span>
                  )}
                </div>
                <div>{sanitizeGrafrText(op.message)}</div>
              </li>
            ))}
          </ul>
        )}

        {shaclViolations.length > 0 && (
          <ul className="violation-card-list">
            {shaclViolations.map((v, idx) => (
              <li key={`${v.focus_node}-${idx}`} className="violation-card">
                <div className="section-head-row">
                  <strong>{v.display_name}</strong>
                  {v.capability_label && (
                    <span className="c4-kind-pill">{v.capability_label}</span>
                  )}
                </div>
                <div>{v.plain_message}</div>
                <div className="drawer-muted">{v.remediation_hint}</div>
              </li>
            ))}
          </ul>
        )}

        <div className="button-bar">
          <button
            type="button"
            className="c4-btn-secondary"
            disabled={busy}
            onClick={() => void onRunVerify('full')}
          >
            Run Full Checks
          </button>
          <button
            type="button"
            className="c4-btn-primary"
            disabled={busy || !plan?.active}
            onClick={() => void onCompletePlan()}
          >
            Complete Plan
          </button>
        </div>
      </div>

      {diff && diff.out_of_scope_paths.length > 0 && (
        <div className="drawer-section">
          <h3>Out-of-Scope Edits ({diff.out_of_scope_paths.length})</h3>
          <ul className="compact-list">
            {diff.out_of_scope_paths.map((p) => (
              <li key={p}>
                <code>{p}</code>
              </li>
            ))}
          </ul>
        </div>
      )}

      {diff && diff.added_entities.length > 0 && (
        <div className="drawer-section">
          <h3>Added Items ({diff.added_entities.length})</h3>
          <ul className="compact-list">
            {diff.added_entities.map((e) => (
              <li key={e.entity_iri}>
                <strong>{e.qualified_name}</strong>{' '}
                <span className="drawer-muted">({e.repo_path})</span>
              </li>
            ))}
          </ul>
        </div>
      )}

      {diff && diff.interface_changed_entities.length > 0 && (
        <div className="drawer-section">
          <h3>Interface Changed ({diff.interface_changed_entities.length})</h3>
          <ul className="compact-list">
            {diff.interface_changed_entities.map((e) => (
              <li key={e.entity_iri}>
                <strong>{e.qualified_name}</strong>{' '}
                <span className="drawer-muted">({e.repo_path})</span>
              </li>
            ))}
          </ul>
        </div>
      )}

      {diff && diff.removed_entities.length > 0 && (
        <div className="drawer-section">
          <h3>Removed Items ({diff.removed_entities.length})</h3>
          <ul className="compact-list">
            {diff.removed_entities.map((e) => (
              <li key={e.entity_iri}>
                <strong>{e.qualified_name}</strong>{' '}
                <span className="drawer-muted">({e.repo_path})</span>
              </li>
            ))}
          </ul>
        </div>
      )}

      {diff && diff.undocumented_public_entities.length > 0 && (
        <div className="drawer-section">
          <h3>Undocumented Public Items ({diff.undocumented_public_entities.length})</h3>
          <ul className="compact-list">
            {diff.undocumented_public_entities.map((e) => (
              <li key={e.entity_iri}>
                <strong>{e.qualified_name}</strong>{' '}
                <span className="drawer-muted">({e.repo_path})</span>
              </li>
            ))}
          </ul>
        </div>
      )}

      {diff && diff.newly_drifted_bindings.length > 0 && (
        <div className="drawer-section">
          <h3>Newly Drifted Descriptions ({diff.newly_drifted_bindings.length})</h3>
          <ul className="compact-list">
            {diff.newly_drifted_bindings.map((b) => (
              <li key={b.binding_iri}>
                {friendlyEndpointLabel(b.subject_entity_iri)} →{' '}
                {friendlyEndpointLabel(b.concept_iri)}
              </li>
            ))}
          </ul>
        </div>
      )}
    </aside>
  );
}
