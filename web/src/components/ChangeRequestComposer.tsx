import { useEffect, useState } from 'react';
import { isAbortError, studioApi } from '../api';
import {
  displayNodeName,
  friendlyKindLabel,
  friendlyPlanOpLabel,
  friendlyRiskLabel,
  isImpactEligibleNode,
} from '../audience';
import type {
  HierarchyNode,
  ImpactAnalysisResponse,
  InstallShapeTemplateRequest,
  PlanBriefResponse,
  PlanMutateRequest,
  ReconciliationPlanReport,
  SearchResultItem,
  VerificationReport,
} from '../types';

type ComposerAction = 'behavior' | 'add_item' | 'connect' | 'guardrail';

interface ChangeRequestComposerProps {
  plan: ReconciliationPlanReport | null;
  selectedNode: HierarchyNode | null;
  navConcept?: { id: string; label: string };
  navModule?: { id: string; label: string };
  includeHeuristic: boolean;
  lastVerification: VerificationReport | null;
  refreshTick: number;
  onMutate: (req: PlanMutateRequest) => Promise<void>;
  onInstallTemplate: (req: InstallShapeTemplateRequest) => Promise<void>;
  onRunVerify: (allowGovernanceEdits: boolean) => Promise<void>;
  onClose: () => void;
}

interface AreaPickerProps {
  id: string;
  label: string;
  placeholder: string;
  selected: { id: string; label: string } | null;
  onSelect: (item: { id: string; label: string } | null) => void;
}

function AreaSearchPicker({ id, label, placeholder, selected, onSelect }: AreaPickerProps) {
  const [query, setQuery] = useState('');
  const [matches, setMatches] = useState<SearchResultItem[]>([]);
  const [searching, setSearching] = useState(false);

  useEffect(() => {
    const trimmed = query.trim();
    if (!trimmed || selected) {
      setMatches([]);
      setSearching(false);
      return;
    }
    const controller = new AbortController();
    setSearching(true);
    const timer = setTimeout(() => {
      studioApi
        .searchGraph({ q: trimmed, scope: 'all', limit: 8 }, controller.signal)
        .then((res) => {
          if (!controller.signal.aborted) {
            setMatches(res.results);
            setSearching(false);
          }
        })
        .catch((err) => {
          if (!controller.signal.aborted && !isAbortError(err)) {
            setMatches([]);
            setSearching(false);
          }
        });
    }, 180);

    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [query, selected]);

  if (selected) {
    return (
      <div className="field-label">
        <span>{label}</span>
        <div className="selected-chip-row">
          <span className="selected-area-chip">{selected.label}</span>
          <button
            type="button"
            className="c4-btn-secondary"
            onClick={() => {
              onSelect(null);
              setQuery('');
            }}
          >
            Change
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="field-label">
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        type="search"
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        placeholder={placeholder}
      />
      {searching && <div className="drawer-muted">Searching…</div>}
      {matches.length > 0 && (
        <div className="picker-results" role="listbox" aria-label={label}>
          {matches.map((item) => (
            <button
              key={item.id}
              type="button"
              className="picker-result-item"
              onClick={() => {
                onSelect({ id: item.id, label: item.display_name });
                setQuery('');
                setMatches([]);
              }}
            >
              <strong>{item.display_name}</strong>{' '}
              <span className="drawer-muted">
                ({friendlyKindLabel(item.kind, item.entity_kind)})
              </span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

function getScopeInfo(
  selectedNode: HierarchyNode | null,
  navConcept?: { id: string; label: string },
  navModule?: { id: string; label: string },
): { badge: string; name: string } {
  if (selectedNode) {
    const name = displayNodeName(selectedNode);
    if (selectedNode.kind === 'domain_concept') {
      return { badge: 'Broader Scope', name };
    }
    if (selectedNode.kind === 'module' || selectedNode.kind === 'planned_module') {
      return { badge: 'Component Scope', name };
    }
    return { badge: 'Micro Scope', name };
  }
  if (navModule) {
    return { badge: 'Component Scope', name: navModule.label };
  }
  if (navConcept) {
    return { badge: 'Broader Scope', name: navConcept.label };
  }
  return { badge: 'Project Scope', name: 'Whole Codebase' };
}

export function ChangeRequestComposer({
  plan,
  selectedNode,
  navConcept,
  navModule,
  includeHeuristic,
  lastVerification,
  refreshTick,
  onMutate,
  onInstallTemplate,
  onRunVerify,
  onClose,
}: ChangeRequestComposerProps) {
  const [activeAction, setActiveAction] = useState<ComposerAction>('behavior');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [copyFeedback, setCopyFeedback] = useState<'prompt' | 'spec' | null>(null);

  // Blast radius preview for currently scoped item
  const [impact, setImpact] = useState<ImpactAnalysisResponse | null>(null);

  // Plan brief for agent handoff
  const [brief, setBrief] = useState<PlanBriefResponse | null>(null);

  // 1. Describe a Behavior Change
  const [behaviorText, setBehaviorText] = useState('');

  // 2. Add New Capability / API / Function
  const [newName, setNewName] = useState('');
  const [newKind, setNewKind] = useState('Endpoint');
  const [newAreaPath, setNewAreaPath] = useState('');
  const [newGoal, setNewGoal] = useState('');

  // 3. Connect or Decouple Areas
  const [connectMode, setConnectMode] = useState<'connect' | 'decouple'>('connect');
  const [sourceArea, setSourceArea] = useState<{ id: string; label: string } | null>(
    selectedNode ? { id: selectedNode.id, label: displayNodeName(selectedNode) } : null,
  );
  const [targetArea, setTargetArea] = useState<{ id: string; label: string } | null>(null);
  const [connectReason, setConnectReason] = useState('');

  // 4. Add Permanent Guardrail
  const [guardrailKind, setGuardrailKind] = useState<
    'no-circular-modules' | 'forbid-dependency' | 'require-endpoint-concept'
  >('no-circular-modules');
  const [forbidFrom, setForbidFrom] = useState('');
  const [forbidToKind, setForbidToKind] = useState<'module' | 'external'>('module');
  const [forbidTo, setForbidTo] = useState('');

  const selectedNodeId = selectedNode?.id ?? null;
  const selectedNodeKind = selectedNode?.kind ?? null;
  const selectedNodeDisplayName = selectedNode ? displayNodeName(selectedNode) : null;
  const selectedNodeRepoPath = selectedNode?.repo_path ?? null;
  const impactEligible = selectedNode ? isImpactEligibleNode(selectedNode) : false;

  useEffect(() => {
    setSourceArea(
      selectedNodeId && selectedNodeDisplayName
        ? { id: selectedNodeId, label: selectedNodeDisplayName }
        : null,
    );
    if (selectedNodeRepoPath) {
      setNewAreaPath(selectedNodeRepoPath);
    }
  }, [selectedNodeId, selectedNodeDisplayName, selectedNodeRepoPath]);

  useEffect(() => {
    if (!selectedNodeId || !impactEligible) {
      setImpact(null);
      return;
    }
    const controller = new AbortController();
    studioApi
      .getImpact(
        { iri: selectedNodeId, depth: 3, include_heuristic: includeHeuristic },
        controller.signal,
      )
      .then((res) => {
        if (!controller.signal.aborted) setImpact(res);
      })
      .catch((err) => {
        if (!controller.signal.aborted && !isAbortError(err)) setImpact(null);
      });
    return () => {
      controller.abort();
    };
  }, [selectedNodeId, selectedNodeKind, impactEligible, includeHeuristic, refreshTick]);

  const planActive = Boolean(plan?.active);
  const planTotal = plan?.total_operations ?? 0;
  const planSatisfied = plan?.satisfied_count ?? 0;

  useEffect(() => {
    if (!planActive) {
      setBrief(null);
      return;
    }
    const controller = new AbortController();
    studioApi
      .getPlanBrief(includeHeuristic, controller.signal)
      .then((res) => {
        if (!controller.signal.aborted) setBrief(res);
      })
      .catch((err) => {
        if (!controller.signal.aborted && !isAbortError(err)) setBrief(null);
      });
    return () => {
      controller.abort();
    };
  }, [planActive, planTotal, planSatisfied, includeHeuristic, refreshTick]);

  async function runAction(fn: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await fn();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Unable to save change request');
    } finally {
      setBusy(false);
    }
  }

  async function copyText(text: string, which: 'prompt' | 'spec') {
    try {
      if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(text);
      }
      setCopyFeedback(which);
      setTimeout(() => setCopyFeedback((curr) => (curr === which ? null : curr)), 2000);
    } catch {
      setCopyFeedback(which);
      setTimeout(() => setCopyFeedback((curr) => (curr === which ? null : curr)), 2000);
    }
  }

  const scope = getScopeInfo(selectedNode, navConcept, navModule);
  const activeConceptIri =
    selectedNode?.kind === 'domain_concept' ? selectedNode.id : navConcept?.id;
  const activeModulePath =
    selectedNode?.repo_path ??
    (navModule?.id.startsWith('urn:grafr:entity:')
      ? navModule.id.slice('urn:grafr:entity:'.length)
      : undefined);

  const allOperations = plan
    ? [...plan.unsatisfied_operations, ...plan.satisfied_operations]
    : [];

  return (
    <aside className="studio-drawer change-composer" data-testid="change-request-composer">
      <div className="drawer-header">
        <h2>Change Requests</h2>
        <button type="button" className="c4-btn-secondary" onClick={onClose}>
          Close
        </button>
      </div>

      <div className="scope-header-card">
        <div className="section-head-row">
          <span className="scope-pill">
            {scope.badge}: {scope.name}
          </span>
          {impact && (
            <span className={`risk-pill risk-${impact.risk_level}`}>
              {friendlyRiskLabel(impact.risk_level)}
            </span>
          )}
        </div>
        {impact && <div className="drawer-muted">{impact.risk_summary}</div>}
      </div>

      {error && (
        <div className="drawer-error" role="alert">
          {error}
        </div>
      )}

      <div className="composer-tabs" role="tablist" aria-label="Change request actions">
        <button
          type="button"
          role="tab"
          aria-selected={activeAction === 'behavior'}
          className={`inspector-tab ${activeAction === 'behavior' ? 'active' : ''}`}
          onClick={() => setActiveAction('behavior')}
        >
          Behavior
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeAction === 'add_item'}
          className={`inspector-tab ${activeAction === 'add_item' ? 'active' : ''}`}
          onClick={() => setActiveAction('add_item')}
        >
          New Item
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeAction === 'connect'}
          className={`inspector-tab ${activeAction === 'connect' ? 'active' : ''}`}
          onClick={() => setActiveAction('connect')}
        >
          Connect
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeAction === 'guardrail'}
          className={`inspector-tab ${activeAction === 'guardrail' ? 'active' : ''}`}
          onClick={() => setActiveAction('guardrail')}
        >
          Guardrail
        </button>
      </div>

      {activeAction === 'behavior' && (
        <div className="drawer-section">
          <h3>Describe a Behavior Change</h3>
          <label className="field-label">
            <span>What should change?</span>
            <textarea
              rows={3}
              value={behaviorText}
              onChange={(e) => setBehaviorText(e.target.value)}
              placeholder="Example: Retry card authorization once on transient network timeout and surface a friendly message."
            />
          </label>
          <button
            type="button"
            className="c4-btn-primary"
            disabled={busy || !behaviorText.trim()}
            onClick={() =>
              void runAction(async () => {
                const isConceptScope = selectedNode?.kind === 'domain_concept';
                await onMutate({
                  action: 'intent_spec',
                  target_entity:
                    selectedNode && !isConceptScope ? selectedNode.id : undefined,
                  bound_concept: activeConceptIri,
                  intent_prompt: behaviorText.trim(),
                });
                setBehaviorText('');
              })
            }
          >
            Add Behavior Change
          </button>
        </div>
      )}

      {activeAction === 'add_item' && (
        <div className="drawer-section">
          <h3>Add New Capability / API / Function</h3>
          <label className="field-label">
            <span>Friendly Name</span>
            <input
              type="text"
              value={newName}
              onChange={(e) => setNewName(e.target.value)}
              placeholder="RefundPayment"
            />
          </label>
          <label className="field-label">
            <span>Item Type</span>
            <select value={newKind} onChange={(e) => setNewKind(e.target.value)}>
              <option value="Endpoint">API Endpoint</option>
              <option value="Callable">Function</option>
              <option value="TypeDefinition">Data Model</option>
              <option value="DataStore">Database</option>
              <option value="Module">Component</option>
            </select>
          </label>
          <label className="field-label">
            <span>Component / File (optional)</span>
            <input
              type="text"
              value={newAreaPath}
              onChange={(e) => setNewAreaPath(e.target.value)}
              placeholder={activeModulePath ?? 'e.g. billing/refunds'}
            />
          </label>
          <label className="field-label">
            <span>Goal / Intent</span>
            <textarea
              rows={2}
              value={newGoal}
              onChange={(e) => setNewGoal(e.target.value)}
              placeholder="Describe what this new item should accomplish."
            />
          </label>
          <button
            type="button"
            className="c4-btn-primary"
            disabled={busy || !newName.trim()}
            onClick={() =>
              void runAction(async () => {
                await onMutate({
                  action: 'require_entity',
                  entity_kind: newKind,
                  repo_path: newAreaPath.trim() || activeModulePath || undefined,
                  qualified_name: newName.trim(),
                  bound_concept: activeConceptIri,
                  intent_prompt: newGoal.trim() || undefined,
                });
                setNewName('');
                setNewGoal('');
              })
            }
          >
            Add Planned Item
          </button>
        </div>
      )}

      {activeAction === 'connect' && (
        <div className="drawer-section">
          <h3>Connect or Decouple Areas</h3>
          <div className="button-bar">
            <button
              type="button"
              className={connectMode === 'connect' ? 'c4-btn-primary' : 'c4-btn-secondary'}
              onClick={() => setConnectMode('connect')}
            >
              Connect
            </button>
            <button
              type="button"
              className={connectMode === 'decouple' ? 'c4-btn-danger' : 'c4-btn-secondary'}
              onClick={() => setConnectMode('decouple')}
            >
              Decouple
            </button>
          </div>
          <AreaSearchPicker
            id="connect-source-search"
            label="Starting Area"
            placeholder="Search for starting capability, component, or function…"
            selected={sourceArea}
            onSelect={setSourceArea}
          />
          <AreaSearchPicker
            id="connect-target-search"
            label="Target Area"
            placeholder="Search for target capability, component, or function…"
            selected={targetArea}
            onSelect={setTargetArea}
          />
          <label className="field-label">
            <span>Why? (optional)</span>
            <input
              type="text"
              value={connectReason}
              onChange={(e) => setConnectReason(e.target.value)}
              placeholder="Explain why these areas should be connected or separated."
            />
          </label>
          <button
            type="button"
            className={connectMode === 'connect' ? 'c4-btn-primary' : 'c4-btn-danger'}
            disabled={busy || !sourceArea || !targetArea || sourceArea.id === targetArea.id}
            onClick={() =>
              void runAction(async () => {
                await onMutate({
                  action: connectMode === 'connect' ? 'require_relation' : 'forbid_relation',
                  source: sourceArea!.id,
                  target: targetArea!.id,
                  relation_kind: 'dependsOn',
                  intent_prompt: connectReason.trim() || undefined,
                });
                setTargetArea(null);
                setConnectReason('');
              })
            }
          >
            {connectMode === 'connect' ? 'Add Connection Rule' : 'Add Decouple Rule'}
          </button>
        </div>
      )}

      {activeAction === 'guardrail' && (
        <div className="drawer-section">
          <h3>Add Permanent Guardrail</h3>
          <label className="field-label">
            <span>Choose a rule</span>
            <select
              value={guardrailKind}
              onChange={(e) =>
                setGuardrailKind(
                  e.target.value as
                    | 'no-circular-modules'
                    | 'forbid-dependency'
                    | 'require-endpoint-concept',
                )
              }
            >
              <option value="no-circular-modules">
                Prevent circular dependencies between components
              </option>
              <option value="forbid-dependency">
                Prevent one area from using another area or service
              </option>
              <option value="require-endpoint-concept">
                Require every API endpoint to map to a verified capability
              </option>
            </select>
          </label>

          {guardrailKind === 'no-circular-modules' && (
            <p className="drawer-muted">
              Guarantees components never depend on each other in a loop.
            </p>
          )}
          {guardrailKind === 'require-endpoint-concept' && (
            <p className="drawer-muted">
              Guarantees every public API endpoint belongs to a verified business capability.
            </p>
          )}
          {guardrailKind === 'forbid-dependency' && (
            <div className="guardrail-sentence">
              <label className="field-label">
                <span>Prevent area</span>
                <input
                  type="text"
                  value={forbidFrom}
                  onChange={(e) => setForbidFrom(e.target.value)}
                  placeholder="src/web"
                />
              </label>
              <label className="field-label">
                <span>from using</span>
                <select
                  value={forbidToKind}
                  onChange={(e) => setForbidToKind(e.target.value as 'module' | 'external')}
                >
                  <option value="module">Internal area</option>
                  <option value="external">External service/package</option>
                </select>
              </label>
              <label className="field-label">
                <span>Target</span>
                <input
                  type="text"
                  value={forbidTo}
                  onChange={(e) => setForbidTo(e.target.value)}
                  placeholder={forbidToKind === 'module' ? 'src/legacy' : 'cargo:sqlx'}
                />
              </label>
            </div>
          )}

          <button
            type="button"
            className="c4-btn-primary"
            disabled={
              busy ||
              (guardrailKind === 'forbid-dependency' &&
                (!forbidFrom.trim() || !forbidTo.trim()))
            }
            onClick={() =>
              void runAction(async () => {
                if (guardrailKind === 'forbid-dependency') {
                  await onInstallTemplate({
                    template: 'forbid-dependency',
                    from: forbidFrom.trim(),
                    ...(forbidToKind === 'module'
                      ? { to: forbidTo.trim() }
                      : { to_external: forbidTo.trim() }),
                  });
                  setForbidFrom('');
                  setForbidTo('');
                } else {
                  await onInstallTemplate({ template: guardrailKind });
                }
              })
            }
          >
            Enable Guardrail
          </button>
        </div>
      )}

      <div className="drawer-section">
        <h3>
          Active Checklist ({plan?.satisfied_count ?? 0} of {plan?.total_operations ?? 0} done)
        </h3>
        {allOperations.length === 0 ? (
          <div className="drawer-muted">
            No active change requests yet. Add one above to prepare a clear coding handoff.
          </div>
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
                    {friendlyPlanOpLabel(op.kind)} · {op.satisfied ? 'Done' : 'Pending'}
                  </span>
                  <button
                    type="button"
                    className="c4-btn-danger"
                    aria-label={`Remove ${friendlyPlanOpLabel(op.kind)}`}
                    disabled={busy}
                    onClick={() =>
                      void runAction(() =>
                        onMutate({ action: 'remove', operation_iri: op.operation_iri }),
                      )
                    }
                  >
                    Remove
                  </button>
                </div>
                <div>{op.message}</div>
              </li>
            ))}
          </ul>
        )}

        <div className="button-bar">
          <button
            type="button"
            className="c4-btn-secondary"
            disabled={busy}
            onClick={() => void runAction(() => onRunVerify(true))}
          >
            Run Checks
          </button>
          <button
            type="button"
            className="c4-btn-primary"
            disabled={busy || !planActive}
            onClick={() =>
              void runAction(() =>
                onMutate({
                  action: 'complete',
                  force: false,
                  include_heuristic: includeHeuristic,
                }),
              )
            }
          >
            Approve &amp; Complete
          </button>
        </div>

        {lastVerification && (
          <div className={lastVerification.passed ? 'status-ok' : 'drawer-error'}>
            Checks {lastVerification.passed ? 'passed — ready to approve.' : 'found issues to fix.'}
          </div>
        )}
      </div>

      {planActive && brief && (
        <div className="drawer-section" data-testid="agent-handoff-section">
          <h3>Agent Handoff Brief</h3>
          <p className="explorer-summary-text">{brief.scope_summary}</p>
          {brief.affected_capabilities.length > 0 && (
            <div className="chip-row">
              {brief.affected_capabilities.map((cap) => (
                <span key={cap} className="c4-kind-pill">
                  {cap}
                </span>
              ))}
            </div>
          )}
          {brief.affected_modules.length > 0 && (
            <div className="chip-row">
              {brief.affected_modules.map((mod) => (
                <span key={mod} className="items-pill">
                  {mod}
                </span>
              ))}
            </div>
          )}
          <div className="button-bar">
            <button
              type="button"
              className="c4-btn-primary"
              onClick={() => void copyText(brief.agent_prompt, 'prompt')}
            >
              {copyFeedback === 'prompt' ? 'Copied Prompt!' : 'Copy Coding Agent Prompt'}
            </button>
            <button
              type="button"
              className="c4-btn-secondary"
              onClick={() => void copyText(brief.markdown_spec, 'spec')}
            >
              {copyFeedback === 'spec' ? 'Copied Spec!' : 'Copy Spec (Markdown)'}
            </button>
          </div>
          <details className="brief-preview">
            <summary>Preview Coding Agent Prompt</summary>
            <pre className="turtle-pre" data-testid="plan-brief-agent-prompt">
              {brief.agent_prompt}
            </pre>
          </details>
          <details className="brief-preview">
            <summary>Preview Markdown Spec</summary>
            <pre className="turtle-pre" data-testid="plan-brief-markdown-spec">
              {brief.markdown_spec}
            </pre>
          </details>
        </div>
      )}
    </aside>
  );
}
