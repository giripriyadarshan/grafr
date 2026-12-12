import { useState } from 'react';
import type {
  EvaluatedPlanOperation,
  PlanMutateRequest,
  ReconciliationPlanReport,
  VerificationReport,
} from '../types';

interface ChangePlanDrawerProps {
  plan: ReconciliationPlanReport | null;
  includeHeuristic: boolean;
  lastVerification: VerificationReport | null;
  canvasConnectionMode: 'require_relation' | 'forbid_relation';
  onChangeCanvasConnectionMode: (mode: 'require_relation' | 'forbid_relation') => void;
  onMutate: (req: PlanMutateRequest) => Promise<void>;
  onRunVerify: (allowGovernanceEdits: boolean) => Promise<void>;
  onClose: () => void;
}

export function ChangePlanDrawer({
  plan,
  includeHeuristic,
  lastVerification,
  canvasConnectionMode,
  onChangeCanvasConnectionMode,
  onMutate,
  onRunVerify,
  onClose,
}: ChangePlanDrawerProps) {
  const [entityKind, setEntityKind] = useState('Callable');
  const [repoPath, setRepoPath] = useState('');
  const [qualifiedName, setQualifiedName] = useState('');
  const [boundConcept, setBoundConcept] = useState('');
  const [entityIntent, setEntityIntent] = useState('');

  const [relSource, setRelSource] = useState('');
  const [relTarget, setRelTarget] = useState('');
  const [relKind, setRelKind] = useState('dependsOn');

  const [intentTarget, setIntentTarget] = useState('');
  const [intentConcept, setIntentConcept] = useState('');
  const [intentPrompt, setIntentPrompt] = useState('');

  const [bindValues, setBindValues] = useState<Record<string, string>>({});
  const [allowGovEdits, setAllowGovEdits] = useState(true);
  const [forceComplete, setForceComplete] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function runAction(fn: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await fn();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Change Plan mutation failed');
    } finally {
      setBusy(false);
    }
  }

  const allOperations: EvaluatedPlanOperation[] = plan
    ? [...plan.unsatisfied_operations, ...plan.satisfied_operations]
    : [];

  return (
    <aside className="studio-drawer" data-testid="change-plan-drawer">
      <div className="drawer-header">
        <h2>Change Plan (.grafr/desired.trig)</h2>
        <button type="button" className="c4-btn-secondary" onClick={onClose}>
          Close
        </button>
      </div>

      {error && (
        <div className="drawer-error" role="alert">
          {error}
        </div>
      )}

      <div className="drawer-section">
        <div className="kv-row">
          <strong>Status:</strong>{' '}
          <span>
            {plan?.active
              ? `${plan.satisfied_count}/${plan.total_operations} satisfied (${plan.unsatisfied_count} pending)`
              : 'Empty at rest (0 operations)'}
          </span>
        </div>

        <div className="kv-row">
          <strong>Canvas Drag-Connect Mode:</strong>
          <div className="button-bar">
            <button
              type="button"
              className={
                canvasConnectionMode === 'require_relation' ? 'c4-btn-primary' : 'c4-btn-secondary'
              }
              onClick={() => onChangeCanvasConnectionMode('require_relation')}
            >
              Draw RequireRelation
            </button>
            <button
              type="button"
              className={
                canvasConnectionMode === 'forbid_relation' ? 'c4-btn-danger' : 'c4-btn-secondary'
              }
              onClick={() => onChangeCanvasConnectionMode('forbid_relation')}
            >
              Draw ForbidRelation
            </button>
          </div>
        </div>

        <label className="filter-toggle">
          <input
            type="checkbox"
            checked={allowGovEdits}
            onChange={(e) => setAllowGovEdits(e.target.checked)}
          />
          <span>Allow working-tree Governance edits during verify</span>
        </label>

        <label className="filter-toggle">
          <input
            type="checkbox"
            checked={forceComplete}
            onChange={(e) => setForceComplete(e.target.checked)}
          />
          <span>Force complete even if unsatisfied</span>
        </label>

        <div className="button-bar">
          <button
            type="button"
            className="c4-btn-primary"
            disabled={busy}
            onClick={() => runAction(() => onRunVerify(allowGovEdits))}
          >
            Verify Plan
          </button>
          <button
            type="button"
            className="c4-btn-secondary"
            disabled={busy}
            onClick={() =>
              runAction(() =>
                onMutate({
                  action: 'complete',
                  force: forceComplete,
                  include_heuristic: includeHeuristic,
                }),
              )
            }
          >
            Complete Plan
          </button>
        </div>

        {lastVerification && (
          <div className={lastVerification.passed ? 'status-ok' : 'drawer-error'}>
            Verification: {lastVerification.passed ? 'PASSED' : 'FAILED'} (Governance:{' '}
            {lastVerification.governance.passed ? 'OK' : 'FAIL'}, Semantic:{' '}
            {lastVerification.semantic_gate.passed ? 'OK' : 'FAIL'}, Behavioral:{' '}
            {lastVerification.behavioral_gate.passed ? 'OK' : 'FAIL'})
          </div>
        )}
      </div>

      <div className="drawer-section">
        <h3>1. Add RequireEntity Placeholder</h3>
        <label className="field-label">
          <span>Entity Kind</span>
          <select value={entityKind} onChange={(e) => setEntityKind(e.target.value)}>
            <option value="Callable">Callable</option>
            <option value="TypeDefinition">TypeDefinition</option>
            <option value="Endpoint">Endpoint</option>
            <option value="DataStore">DataStore</option>
            <option value="Module">Module</option>
          </select>
        </label>
        <label className="field-label">
          <span>Repo Path</span>
          <input
            type="text"
            value={repoPath}
            onChange={(e) => setRepoPath(e.target.value)}
            placeholder="src/payments/gateway.rs"
          />
        </label>
        <label className="field-label">
          <span>Qualified Name</span>
          <input
            type="text"
            value={qualifiedName}
            onChange={(e) => setQualifiedName(e.target.value)}
            placeholder="PaymentGateway::charge"
          />
        </label>
        <label className="field-label">
          <span>Domain Concept</span>
          <input
            type="text"
            value={boundConcept}
            onChange={(e) => setBoundConcept(e.target.value)}
            placeholder="urn:grafr:concept:orders"
          />
        </label>
        <label className="field-label">
          <span>Entity Intent</span>
          <input
            type="text"
            value={entityIntent}
            onChange={(e) => setEntityIntent(e.target.value)}
            placeholder="Behavioral summary for this required entity"
          />
        </label>
        <button
          type="button"
          className="c4-btn-primary"
          disabled={busy}
          onClick={() =>
            runAction(async () => {
              await onMutate({
                action: 'require_entity',
                entity_kind: entityKind || undefined,
                repo_path: repoPath.trim() || undefined,
                qualified_name: qualifiedName.trim() || undefined,
                bound_concept: boundConcept.trim() || undefined,
                intent_prompt: entityIntent.trim() || undefined,
              });
              setRepoPath('');
              setQualifiedName('');
              setBoundConcept('');
              setEntityIntent('');
            })
          }
        >
          Add RequireEntity
        </button>
      </div>

      <div className="drawer-section">
        <h3>2. RequireRelation / ForbidRelation</h3>
        <label className="field-label">
          <span>Relation Source</span>
          <input
            type="text"
            value={relSource}
            onChange={(e) => setRelSource(e.target.value)}
            placeholder="urn:grafr:entity:src/api.rs#handler or src/api.rs"
          />
        </label>
        <label className="field-label">
          <span>Relation Target</span>
          <input
            type="text"
            value={relTarget}
            onChange={(e) => setRelTarget(e.target.value)}
            placeholder="urn:grafr:entity:src/service.rs#call or src/legacy.rs"
          />
        </label>
        <label className="field-label">
          <span>Relation Kind</span>
          <select value={relKind} onChange={(e) => setRelKind(e.target.value)}>
            <option value="dependsOn">dependsOn</option>
            <option value="calls">calls</option>
            <option value="communicatesVia">communicatesVia</option>
          </select>
        </label>
        <div className="button-bar">
          <button
            type="button"
            className="c4-btn-primary"
            disabled={busy || !relSource.trim() || !relTarget.trim()}
            onClick={() =>
              runAction(() =>
                onMutate({
                  action: 'require_relation',
                  source: relSource.trim(),
                  target: relTarget.trim(),
                  relation_kind: relKind || undefined,
                }),
              )
            }
          >
            Add RequireRelation
          </button>
          <button
            type="button"
            className="c4-btn-danger"
            disabled={busy || !relSource.trim() || !relTarget.trim()}
            onClick={() =>
              runAction(() =>
                onMutate({
                  action: 'forbid_relation',
                  source: relSource.trim(),
                  target: relTarget.trim(),
                  relation_kind: relKind || undefined,
                }),
              )
            }
          >
            Add ForbidRelation
          </button>
        </div>
      </div>

      <div className="drawer-section">
        <h3>3. Attach IntentSpec</h3>
        <label className="field-label">
          <span>Intent Target</span>
          <input
            type="text"
            value={intentTarget}
            onChange={(e) => setIntentTarget(e.target.value)}
            placeholder="urn:grafr:entity:... or operation IRI"
          />
        </label>
        <label className="field-label">
          <span>Intent Concept (optional)</span>
          <input
            type="text"
            value={intentConcept}
            onChange={(e) => setIntentConcept(e.target.value)}
            placeholder="urn:grafr:concept:orders"
          />
        </label>
        <label className="field-label">
          <span>Intent Prompt</span>
          <textarea
            rows={2}
            value={intentPrompt}
            onChange={(e) => setIntentPrompt(e.target.value)}
            placeholder="Natural-language acceptance criteria for agent reconciliation"
          />
        </label>
        <button
          type="button"
          className="c4-btn-primary"
          disabled={busy || !intentPrompt.trim()}
          onClick={() =>
            runAction(async () => {
              await onMutate({
                action: 'intent_spec',
                target_entity: intentTarget.trim() || undefined,
                bound_concept: intentConcept.trim() || undefined,
                intent_prompt: intentPrompt.trim(),
              });
              setIntentPrompt('');
            })
          }
        >
          Attach IntentSpec
        </button>
      </div>

      <div className="drawer-section">
        <h3>Active Operations ({allOperations.length})</h3>
        {allOperations.length === 0 ? (
          <div className="drawer-muted">No active Change Operations.</div>
        ) : (
          <ul className="op-list">
            {allOperations.map((op) => (
              <li key={op.operation_iri} className="op-card">
                <div className="op-card-header">
                  <span
                    className={`c4-badge ${
                      op.satisfied ? 'c4-badge-curated' : 'c4-badge-pending_change'
                    }`}
                  >
                    {op.kind} · {op.satisfied ? 'Satisfied' : 'Pending'}
                  </span>
                  <button
                    type="button"
                    className="c4-btn-danger"
                    aria-label={`Remove ${op.operation_iri}`}
                    disabled={busy}
                    onClick={() =>
                      runAction(() =>
                        onMutate({
                          action: 'remove',
                          operation_iri: op.operation_iri,
                        }),
                      )
                    }
                  >
                    Remove
                  </button>
                </div>
                <div>{op.message}</div>
                <code className="muted-inline">{op.operation_iri}</code>

                {op.kind === 'require_entity' && (
                  <div className="bind-row">
                    <input
                      type="text"
                      aria-label={`Realized entity IRI for ${op.operation_iri}`}
                      value={bindValues[op.operation_iri] ?? op.realized_by ?? ''}
                      onChange={(e) =>
                        setBindValues((prev) => ({
                          ...prev,
                          [op.operation_iri]: e.target.value,
                        }))
                      }
                      placeholder="urn:grafr:entity:src/..."
                    />
                    <button
                      type="button"
                      className="c4-btn-secondary"
                      aria-label={`Bind ${op.operation_iri}`}
                      disabled={busy || !(bindValues[op.operation_iri] ?? '').trim()}
                      onClick={() =>
                        runAction(() =>
                          onMutate({
                            action: 'bind',
                            operation_iri: op.operation_iri,
                            realized_entity_iri: (bindValues[op.operation_iri] ?? '').trim(),
                          }),
                        )
                      }
                    >
                      Bind
                    </button>
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
      </div>
    </aside>
  );
}
