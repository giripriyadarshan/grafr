import { useState } from 'react';
import {
  formatViolationFallback,
  friendlyEndpointLabel,
  friendlyPlanOpLabel,
  friendlyRiskLabel,
  sanitizeGrafrText,
} from '../audience';
import type { FriendlyViolation, PlanDraftStatusResponse } from '../types';

export const DRAFT_PLAN_WITH_AGENT_PROMPT = `Draft a Grafr Change Plan before editing code:
1. Call \`search_architecture\` and \`analyze_impact\` to locate the relevant capabilities, modules, and callers.
2. Call \`propose_change_plan\` to stage a structured plan (ScopeFence, RequireEntity, RequireRelation, RequireTest, IntentSpec) into \`.grafr/plan-draft.trig\`.
3. Call \`simulate_change_plan\` until predicted SHACL violations are 0, then wait for human approval in Studio UI or \`grafr plan approve\`.`;

interface PlanDraftReviewCardProps {
  draft: PlanDraftStatusResponse | null;
  hasActivePlan?: boolean;
  busy?: boolean;
  error?: string | null;
  onApprove: (replaceActive: boolean) => Promise<void>;
  onDiscard: () => Promise<void>;
  onSimulate?: () => Promise<void>;
  onClose?: () => void;
}

export function PlanDraftReviewCard({
  draft,
  hasActivePlan = false,
  busy = false,
  error = null,
  onApprove,
  onDiscard,
  onSimulate,
  onClose,
}: PlanDraftReviewCardProps) {
  const [replaceActive, setReplaceActive] = useState(true);
  const [copiedPrompt, setCopiedPrompt] = useState(false);

  async function handleCopyDraftPrompt() {
    try {
      if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(DRAFT_PLAN_WITH_AGENT_PROMPT);
      }
      setCopiedPrompt(true);
      setTimeout(() => setCopiedPrompt(false), 2000);
    } catch {
      setCopiedPrompt(true);
      setTimeout(() => setCopiedPrompt(false), 2000);
    }
  }

  if (!draft || !draft.has_draft) {
    return (
      <section className="draft-review-card" data-testid="plan-draft-review-card">
        <div className="section-head-row">
          <strong>AI Change Plan Drafts</strong>
          <button
            type="button"
            className="c4-btn-secondary"
            onClick={() => void handleCopyDraftPrompt()}
          >
            {copiedPrompt
              ? 'Copied Draft Prompt!'
              : 'Copy "Draft a Plan with AI Agent" Prompt'}
          </button>
        </div>
        <div className="drawer-muted">
          No pending AI-drafted Change Plan in <code>.grafr/plan-draft.trig</code>. Share the prompt
          above with your MCP coding agent to stage a pre-flight verified draft for review.
        </div>
      </section>
    );
  }

  const agentLabel = draft.agent_id
    ? draft.agent_id.split(':').pop() || draft.agent_id
    : 'MCP Agent';
  const sim = draft.simulation;
  const scopeFences = draft.plan.operations.filter((op) => op.kind === 'scope_fence');
  const friendlyViolations: FriendlyViolation[] =
    draft.friendly_violations && draft.friendly_violations.length > 0
      ? draft.friendly_violations
      : (sim?.new_violations ?? []).map(formatViolationFallback);

  return (
    <section
      className="draft-review-card draft-review-card-pending"
      data-testid="plan-draft-review-card"
      role="region"
      aria-label="Pending AI Change Plan Draft"
    >
      <div className="draft-review-header">
        <div className="draft-review-title-group">
          <span className="c4-badge c4-badge-pending_change">Pending Draft</span>
          <strong>Proposed Change Plan from {agentLabel}</strong>
          <span className="items-pill">
            {draft.plan.total_operations}{' '}
            {draft.plan.total_operations === 1 ? 'operation' : 'operations'}
          </span>
        </div>
        <div className="button-bar">
          <button
            type="button"
            className="c4-btn-secondary"
            onClick={() => void handleCopyDraftPrompt()}
          >
            {copiedPrompt
              ? 'Copied Draft Prompt!'
              : 'Copy "Draft a Plan with AI Agent" Prompt'}
          </button>
          {onClose && (
            <button type="button" className="c4-btn-secondary" onClick={onClose}>
              Hide
            </button>
          )}
        </div>
      </div>

      {draft.agent_id && (
        <div className="drawer-muted" title={draft.agent_id}>
          Attributed to: <code>{agentLabel}</code>
        </div>
      )}

      {error && (
        <div className="drawer-error" role="alert">
          {error}
        </div>
      )}

      {sim && (
        <div className="preflight-risk-card" data-testid="preflight-risk-card">
          <div className="section-head-row">
            <strong>Pre-Flight Simulation &amp; Risk Card</strong>
            <div className="button-bar">
              <span className={`risk-pill risk-${sim.risk_level}`}>
                {friendlyRiskLabel(sim.risk_level)}
              </span>
              <span className="items-pill" data-testid="draft-edge-confidence">
                {sim.edge_confidence_summary.resolved_percentage}% Resolved
              </span>
            </div>
          </div>

          <div className={sim.predicted_passed ? 'status-ok' : 'drawer-error'}>
            {sim.predicted_passed
              ? 'Guardrail simulation passed (0 predicted new SHACL violations).'
              : `Guardrail simulation flagged ${sim.new_violations.length} predicted violation(s).`}
          </div>

          {sim.affected_capabilities.length > 0 && (
            <div className="kv-row">
              <strong>Affected Capabilities:</strong>
              <span>{sim.affected_capabilities.join(', ')}</span>
            </div>
          )}

          {sim.affected_endpoints.length > 0 && (
            <div className="kv-row">
              <strong>Affected Endpoints:</strong>
              <span>
                {sim.affected_endpoints.map((ep) => friendlyEndpointLabel(ep)).join(', ')}
              </span>
            </div>
          )}

          {sim.breaking_contract_warnings.length > 0 && (
            <div className="drawer-error" data-testid="draft-breaking-warnings">
              <strong>Breaking Contract Warnings:</strong>
              <ul className="compact-list">
                {sim.breaking_contract_warnings.map((w, idx) => (
                  <li key={idx}>{sanitizeGrafrText(w)}</li>
                ))}
              </ul>
            </div>
          )}

          {friendlyViolations.length > 0 && (
            <ul className="violation-card-list">
              {friendlyViolations.map((v, idx) => (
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
        </div>
      )}

      {scopeFences.length > 0 && (
        <div className="draft-scope-fence" data-testid="draft-scope-fence">
          <strong>Scope Fence Boundaries:</strong>
          {scopeFences.map((fence) => (
            <div key={fence.operation_iri} className="kv-row">
              {fence.allowed_prefixes && fence.allowed_prefixes.length > 0 && (
                <span>
                  Allowed: <code>{fence.allowed_prefixes.join(', ')}</code>
                </span>
              )}
              {fence.frozen_prefixes && fence.frozen_prefixes.length > 0 && (
                <span>
                  Frozen: <code>{fence.frozen_prefixes.join(', ')}</code>
                </span>
              )}
            </div>
          ))}
        </div>
      )}

      <ul className="op-list" data-testid="draft-operations-list">
        {draft.plan.operations.map((op) => (
          <li key={op.operation_iri} className="op-card">
            <div className="op-card-header">
              <span className="c4-badge c4-badge-pending_change">
                {friendlyPlanOpLabel(op.kind)}
              </span>
              {op.repo_path && <span className="drawer-muted">{op.repo_path}</span>}
            </div>
            <div>{sanitizeGrafrText(op.message)}</div>
          </li>
        ))}
      </ul>

      {hasActivePlan && (
        <label className="filter-toggle">
          <input
            type="checkbox"
            checked={replaceActive}
            onChange={(e) => setReplaceActive(e.target.checked)}
          />
          <span>Replace existing active Change Plan on approval</span>
        </label>
      )}

      <div className="button-bar">
        <button
          type="button"
          className="c4-btn-primary"
          disabled={busy}
          onClick={() => void onApprove(hasActivePlan ? replaceActive : false)}
        >
          Approve Plan
        </button>
        <button
          type="button"
          className="c4-btn-danger"
          disabled={busy}
          onClick={() => void onDiscard()}
        >
          Discard Draft
        </button>
        {onSimulate && (
          <button
            type="button"
            className="c4-btn-secondary"
            disabled={busy}
            onClick={() => void onSimulate()}
          >
            Re-run Simulation
          </button>
        )}
      </div>
    </section>
  );
}
