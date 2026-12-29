import { useEffect, useMemo, useRef, useState } from 'react';
import { ApiError, isAbortError, studioApi } from '../api';
import {
  displayNodeName,
  formatTestTraceabilityLabel,
  formatViolationFallback,
  friendlyBadgeExplanation,
  friendlyBadgeLabel,
  friendlyEdgeVerb,
  friendlyEndpointLabel,
  friendlyKindLabel,
  friendlyRiskLabel,
  friendlySummarySourceLabel,
  isConcreteLocalEntity,
  isImpactEligibleNode,
} from '../audience';
import type {
  EntitySourceResponse,
  FlowGraphResponse,
  FriendlyViolation,
  HierarchyEdge,
  HierarchyNode,
  ImpactAnalysisResponse,
  NeighborhoodResponse,
} from '../types';

type InspectorTab = 'overview' | 'flow' | 'impact' | 'code';

interface ExplorerInspectorProps {
  selectedNode: HierarchyNode | null;
  selectedEdge: HierarchyEdge | null;
  neighborhood: NeighborhoodResponse | null;
  includeHeuristic: boolean;
  refreshTick: number;
  onSelectNodeByIri: (target: {
    id: string;
    label: string;
    kind: string;
    summary?: string;
    repo_path?: string;
  }) => void;
  onOpenFlowCanvas: (target: { id: string; label: string }) => void;
  onRequestChangeHere: (target: HierarchyNode) => void;
  onForbidEdge: (edge: HierarchyEdge) => void;
  onClose: () => void;
}

export function ExplorerInspector({
  selectedNode,
  selectedEdge,
  neighborhood,
  includeHeuristic,
  refreshTick,
  onSelectNodeByIri,
  onOpenFlowCanvas,
  onRequestChangeHere,
  onForbidEdge,
  onClose,
}: ExplorerInspectorProps) {
  const [activeTab, setActiveTab] = useState<InspectorTab>('overview');

  const [flowData, setFlowData] = useState<FlowGraphResponse | null>(null);
  const [flowLoading, setFlowLoading] = useState(false);
  const [flowError, setFlowError] = useState<string | null>(null);

  const [impactData, setImpactData] = useState<ImpactAnalysisResponse | null>(null);
  const [impactLoading, setImpactLoading] = useState(false);
  const [impactError, setImpactError] = useState<string | null>(null);

  const [sourceData, setSourceData] = useState<EntitySourceResponse | null>(null);
  const [sourceLoading, setSourceLoading] = useState(false);
  const [sourceError, setSourceError] = useState<string | null>(null);

  const selectedNodeId = selectedNode?.id ?? null;
  const selectedNodeKind = selectedNode?.kind ?? null;
  const impactEligible = selectedNode ? isImpactEligibleNode(selectedNode) : false;
  const concreteSourceEligible = selectedNode ? isConcreteLocalEntity(selectedNode) : false;

  const flowCacheRef = useRef<Map<string, FlowGraphResponse>>(new Map());
  const impactCacheRef = useRef<Map<string, ImpactAnalysisResponse>>(new Map());
  const sourceCacheRef = useRef<Map<string, EntitySourceResponse>>(new Map());
  const lastCacheTickRef = useRef(refreshTick);

  if (lastCacheTickRef.current !== refreshTick) {
    flowCacheRef.current.clear();
    impactCacheRef.current.clear();
    sourceCacheRef.current.clear();
    lastCacheTickRef.current = refreshTick;
  }

  // Clear visible per-node lazy tab payloads when switching selected item.
  useEffect(() => {
    setFlowData(null);
    setFlowError(null);
    setImpactData(null);
    setImpactError(null);
    setSourceData(null);
    setSourceError(null);
  }, [selectedNodeId]);

  // Lazy load Flow Trace tab (cached per nodeId + includeHeuristic + refreshTick).
  useEffect(() => {
    if (!selectedNodeId || activeTab !== 'flow') {
      return;
    }
    const cacheKey = `${selectedNodeId}|${includeHeuristic ? 1 : 0}|${refreshTick}`;
    const cached = flowCacheRef.current.get(cacheKey);
    if (cached) {
      setFlowData(cached);
      setFlowError(null);
      setFlowLoading(false);
      return;
    }

    const controller = new AbortController();
    setFlowLoading(true);
    setFlowError(null);

    studioApi
      .getFlow(
        {
          iri: selectedNodeId,
          direction: 'both',
          depth: 2,
          include_heuristic: includeHeuristic,
        },
        controller.signal,
      )
      .then((res) => {
        if (!controller.signal.aborted) {
          flowCacheRef.current.set(cacheKey, res);
          setFlowData(res);
          setFlowLoading(false);
        }
      })
      .catch((err) => {
        if (!controller.signal.aborted && !isAbortError(err)) {
          setFlowError(err instanceof Error ? err.message : 'Unable to trace flow');
          setFlowLoading(false);
        }
      });

    return () => {
      controller.abort();
    };
  }, [selectedNodeId, selectedNodeKind, activeTab, includeHeuristic, refreshTick]);

  // Lazy load Blast Radius tab (cached per nodeId + includeHeuristic + refreshTick).
  useEffect(() => {
    if (!selectedNodeId || activeTab !== 'impact') {
      return;
    }
    if (!impactEligible) {
      setImpactData(null);
      setImpactError(null);
      setImpactLoading(false);
      return;
    }
    const cacheKey = `${selectedNodeId}|${includeHeuristic ? 1 : 0}|${refreshTick}`;
    const cached = impactCacheRef.current.get(cacheKey);
    if (cached) {
      setImpactData(cached);
      setImpactError(null);
      setImpactLoading(false);
      return;
    }

    const controller = new AbortController();
    setImpactLoading(true);
    setImpactError(null);

    studioApi
      .getImpact(
        {
          iri: selectedNodeId,
          depth: 3,
          include_heuristic: includeHeuristic,
        },
        controller.signal,
      )
      .then((res) => {
        if (!controller.signal.aborted) {
          impactCacheRef.current.set(cacheKey, res);
          setImpactData(res);
          setImpactLoading(false);
        }
      })
      .catch((err) => {
        if (!controller.signal.aborted && !isAbortError(err)) {
          setImpactError(
            err instanceof Error ? err.message : 'Unable to analyze blast radius',
          );
          setImpactLoading(false);
        }
      });

    return () => {
      controller.abort();
    };
  }, [selectedNodeId, selectedNodeKind, impactEligible, activeTab, includeHeuristic, refreshTick]);

  // Lazy load Code Peek tab (cached per nodeId + refreshTick).
  useEffect(() => {
    if (!selectedNodeId || activeTab !== 'code') {
      return;
    }
    if (!concreteSourceEligible) {
      setSourceData(null);
      setSourceError(null);
      setSourceLoading(false);
      return;
    }
    const cacheKey = `${selectedNodeId}|${refreshTick}`;
    const cached = sourceCacheRef.current.get(cacheKey);
    if (cached) {
      setSourceData(cached);
      setSourceError(null);
      setSourceLoading(false);
      return;
    }

    const controller = new AbortController();
    setSourceLoading(true);
    setSourceError(null);

    studioApi
      .getEntitySource({ iri: selectedNodeId, context_lines: 3 }, controller.signal)
      .then((res) => {
        if (!controller.signal.aborted) {
          sourceCacheRef.current.set(cacheKey, res);
          setSourceData(res);
          setSourceLoading(false);
        }
      })
      .catch((err) => {
        if (!controller.signal.aborted && !isAbortError(err)) {
          if (err instanceof ApiError && err.status === 404) {
            setSourceError('Source code snippet is not available for this item.');
          } else {
            setSourceError(
              err instanceof Error ? err.message : 'Unable to load source code preview',
            );
          }
          setSourceLoading(false);
        }
      });

    return () => {
      controller.abort();
    };
  }, [selectedNodeId, selectedNodeKind, concreteSourceEligible, activeTab, refreshTick]);

  const primaryEntity = useMemo(
    () => neighborhood?.entities.find((e) => e.entity_iri === selectedNodeId) ?? null,
    [neighborhood, selectedNodeId],
  );

  const primaryConcept = useMemo(
    () => neighborhood?.domain_concepts.find((c) => c.concept_iri === selectedNodeId) ?? null,
    [neighborhood, selectedNodeId],
  );

  const capabilityTags = useMemo(() => {
    const tags: Array<{ label: string; rationale?: string }> = [];
    const seen = new Set<string>();
    if (primaryEntity) {
      for (const b of primaryEntity.semantic_bindings) {
        const label = b.concept_pref_label ?? friendlyEndpointLabel(b.concept_iri);
        if (!seen.has(label)) {
          seen.add(label);
          tags.push({ label, rationale: b.rationale });
        }
      }
    }
    if (selectedNode?.domain_concepts) {
      for (const c of selectedNode.domain_concepts) {
        const label = c.startsWith('urn:grafr:') ? friendlyEndpointLabel(c) : c;
        if (!seen.has(label)) {
          seen.add(label);
          tags.push({ label });
        }
      }
    }
    return tags;
  }, [primaryEntity, selectedNode]);

  if (!selectedNode && !selectedEdge) {
    return null;
  }

  if (selectedEdge && !selectedNode) {
    const isHeuristic = selectedEdge.confidence.toLowerCase() === 'heuristic';
    return (
      <aside className="studio-drawer" data-testid="explorer-inspector">
        <div className="drawer-header">
          <h2>Connection Details</h2>
          <button type="button" className="c4-btn-secondary" onClick={onClose}>
            Close
          </button>
        </div>

        <div className="drawer-section">
          <h3>{friendlyEdgeVerb(selectedEdge.kind)}</h3>
          <div className="kv-row">
            <strong>From:</strong> <span>{friendlyEndpointLabel(selectedEdge.source)}</span>
          </div>
          <div className="kv-row">
            <strong>To:</strong> <span>{friendlyEndpointLabel(selectedEdge.target)}</span>
          </div>
          <div className="kv-row">
            <strong>Certainty:</strong>{' '}
            <span>{isHeuristic ? 'Suggested connection' : 'Confirmed connection'}</span>
          </div>
          {selectedEdge.contract_keys && selectedEdge.contract_keys.length > 0 && (
            <div className="kv-row">
              <strong>Shared API / Contract:</strong>{' '}
              <span>{selectedEdge.contract_keys.join(', ')}</span>
            </div>
          )}
          <button
            type="button"
            className="c4-btn-danger"
            onClick={() => onForbidEdge(selectedEdge)}
          >
            Block This Connection
          </button>
        </div>
      </aside>
    );
  }

  if (!selectedNode) {
    return null;
  }

  const nodeTitle = displayNodeName(selectedNode);
  const effectiveSummary =
    selectedNode.summary ??
    primaryEntity?.doc_summary ??
    primaryConcept?.definition ??
    `This is a ${friendlyKindLabel(selectedNode.kind, selectedNode.entity_kind).toLowerCase()} in the codebase.`;
  const effectiveSource =
    selectedNode.summary_source ?? (primaryEntity?.doc_summary ? 'docstring' : undefined);

  const effectiveTestCount =
    primaryEntity?.linked_test_count ??
    neighborhood?.linked_test_count ??
    selectedNode.linked_test_count;
  const showTestTraceability =
    selectedNode.kind === 'domain_concept' ||
    selectedNode.kind === 'endpoint' ||
    selectedNode.entity_kind === 'Endpoint' ||
    (effectiveTestCount != null && effectiveTestCount > 0);

  const friendlyViolations: FriendlyViolation[] =
    neighborhood?.friendly_violations && neighborhood.friendly_violations.length > 0
      ? neighborhood.friendly_violations
      : (neighborhood?.shacl_violations ?? []).map(formatViolationFallback);

  return (
    <aside className="studio-drawer explorer-inspector" data-testid="explorer-inspector">
      <div className="drawer-header">
        <div className="inspector-title-group">
          <span className="c4-kind-pill">
            {friendlyKindLabel(selectedNode.kind, selectedNode.entity_kind)}
          </span>
          <h2>{nodeTitle}</h2>
        </div>
        <button type="button" className="c4-btn-secondary" onClick={onClose}>
          Close
        </button>
      </div>

      <div className="inspector-tablist" role="tablist" aria-label="Item details">
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === 'overview'}
          className={`inspector-tab ${activeTab === 'overview' ? 'active' : ''}`}
          onClick={() => setActiveTab('overview')}
        >
          Overview
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === 'flow'}
          className={`inspector-tab ${activeTab === 'flow' ? 'active' : ''}`}
          onClick={() => setActiveTab('flow')}
        >
          Flow Trace
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === 'impact'}
          className={`inspector-tab ${activeTab === 'impact' ? 'active' : ''}`}
          onClick={() => setActiveTab('impact')}
        >
          Blast Radius
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === 'code'}
          className={`inspector-tab ${activeTab === 'code' ? 'active' : ''}`}
          onClick={() => setActiveTab('code')}
        >
          Code Peek
        </button>
      </div>

      {activeTab === 'overview' && (
        <div role="tabpanel" aria-label="Overview" className="inspector-panel">
          <div className="drawer-section">
            <div className="section-head-row">
              <h3>What this does</h3>
              {effectiveSource && (
                <span className="summary-source-pill">
                  {friendlySummarySourceLabel(effectiveSource)}
                </span>
              )}
            </div>
            <p className="explorer-summary-text">{effectiveSummary}</p>
            {showTestTraceability && (
              <div className="test-traceability-row">
                <span
                  className={`test-traceability-pill ${
                    effectiveTestCount && effectiveTestCount > 0 ? 'covered' : 'uncovered'
                  }`}
                  data-testid="test-traceability-badge"
                >
                  {formatTestTraceabilityLabel(effectiveTestCount)}
                </span>
              </div>
            )}
            <div className="button-bar">
              <button
                type="button"
                className="c4-btn-primary"
                onClick={() => onRequestChangeHere(selectedNode)}
              >
                Request Change Here
              </button>
              <button
                type="button"
                className="c4-btn-secondary"
                onClick={() => onOpenFlowCanvas({ id: selectedNode.id, label: nodeTitle })}
              >
                Open Flow Map on Canvas
              </button>
            </div>
          </div>

          {friendlyViolations.length > 0 && (
            <div className="drawer-section" data-testid="friendly-violations-section">
              <h3>Guardrail Issues ({friendlyViolations.length})</h3>
              <ul className="violation-card-list">
                {friendlyViolations.map((v, idx) => (
                  <li key={`${v.focus_node}-${idx}`} className="violation-card">
                    <div className="section-head-row">
                      <strong>{v.display_name}</strong>
                      {v.capability_label && (
                        <span className="c4-kind-pill">{v.capability_label}</span>
                      )}
                    </div>
                    <div className="explorer-summary-text">{v.plain_message}</div>
                    <div className="drawer-muted">
                      <strong>How to fix:</strong> {v.remediation_hint}
                    </div>
                    {(v.repo_path || concreteSourceEligible) && (
                      <div className="button-bar">
                        {v.repo_path && (
                          <span className="drawer-muted">
                            {v.repo_path}
                            {v.start_line != null ? `:${v.start_line}` : ''}
                          </span>
                        )}
                        {concreteSourceEligible && (
                          <button
                            type="button"
                            className="c4-btn-secondary"
                            onClick={() => setActiveTab('code')}
                          >
                            Code Peek
                          </button>
                        )}
                      </div>
                    )}
                  </li>
                ))}
              </ul>
            </div>
          )}

          {selectedNode.badges.length > 0 && (
            <div className="drawer-section">
              <h3>Status</h3>
              <ul className="status-explain-list">
                {selectedNode.badges.map((badge) => (
                  <li key={badge} className="status-explain-item">
                    <span className={`c4-badge c4-badge-${badge}`}>
                      {friendlyBadgeLabel(badge)}
                    </span>
                    <span className="drawer-muted">{friendlyBadgeExplanation(badge)}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}

          {capabilityTags.length > 0 && (
            <div className="drawer-section">
              <h3>Business Capabilities</h3>
              <ul className="compact-list">
                {capabilityTags.map((tag) => (
                  <li key={tag.label}>
                    <strong>{tag.label}</strong>
                    {tag.rationale && <div className="drawer-muted">{tag.rationale}</div>}
                  </li>
                ))}
              </ul>
            </div>
          )}

          <details className="technical-details">
            <summary>Technical Details</summary>
            <div className="technical-details-body">
              <div className="kv-row">
                <strong>ID:</strong> <code>{selectedNode.id}</code>
              </div>
              {selectedNode.repo_path && (
                <div className="kv-row">
                  <strong>File:</strong> <code>{selectedNode.repo_path}</code>
                </div>
              )}
              {(selectedNode.start_line ?? primaryEntity?.start_line) != null && (
                <div className="kv-row">
                  <strong>Lines:</strong>{' '}
                  <code>
                    {selectedNode.start_line ?? primaryEntity?.start_line}–
                    {selectedNode.end_line ?? primaryEntity?.end_line ?? ''}
                  </code>
                </div>
              )}
              {selectedNode.signature && (
                <div className="kv-row">
                  <strong>Signature:</strong> <code>{selectedNode.signature}</code>
                </div>
              )}
              {selectedNode.interface_fingerprint && (
                <div className="kv-row">
                  <strong>Fingerprint:</strong> <code>{selectedNode.interface_fingerprint}</code>
                </div>
              )}
            </div>
          </details>
        </div>
      )}

      {activeTab === 'flow' && (
        <div role="tabpanel" aria-label="Flow Trace" className="inspector-panel">
          <div className="drawer-section">
            <button
              type="button"
              className="c4-btn-primary"
              onClick={() => onOpenFlowCanvas({ id: selectedNode.id, label: nodeTitle })}
            >
              Open Flow Map on Canvas
            </button>
            {flowLoading && <div className="drawer-muted">Tracing connections…</div>}
            {flowError && (
              <div className="drawer-error" role="alert">
                {flowError}
              </div>
            )}
          </div>

          {flowData && (
            <>
              <div className="drawer-section">
                <h3>What Triggers This (Upstream) ({flowData.upstream_steps.length})</h3>
                {flowData.upstream_steps.length === 0 ? (
                  <div className="drawer-muted">Nothing upstream found within 2 steps.</div>
                ) : (
                  <div className="step-card-list">
                    {flowData.upstream_steps.map((step) => (
                      <button
                        key={`up-${step.node_id}`}
                        type="button"
                        className="step-card"
                        onClick={() =>
                          onSelectNodeByIri({
                            id: step.node_id,
                            label: step.display_name,
                            kind: step.kind,
                            summary: step.summary,
                            repo_path: step.repo_path,
                          })
                        }
                      >
                        <div className="step-card-head">
                          <strong>{step.display_name}</strong>
                          <span className="c4-kind-pill">{friendlyKindLabel(step.kind)}</span>
                        </div>
                        {step.summary && <div className="step-card-summary">{step.summary}</div>}
                        <div className="drawer-muted">
                          {Math.abs(step.distance)} {Math.abs(step.distance) === 1 ? 'step' : 'steps'} before
                          {step.via_verb ? ` · ${step.via_verb}` : ''}
                        </div>
                      </button>
                    ))}
                  </div>
                )}
              </div>

              <div className="drawer-section">
                <h3>What This Calls (Downstream) ({flowData.downstream_steps.length})</h3>
                {flowData.downstream_steps.length === 0 ? (
                  <div className="drawer-muted">Nothing downstream found within 2 steps.</div>
                ) : (
                  <div className="step-card-list">
                    {flowData.downstream_steps.map((step) => (
                      <button
                        key={`down-${step.node_id}`}
                        type="button"
                        className="step-card"
                        onClick={() =>
                          onSelectNodeByIri({
                            id: step.node_id,
                            label: step.display_name,
                            kind: step.kind,
                            summary: step.summary,
                            repo_path: step.repo_path,
                          })
                        }
                      >
                        <div className="step-card-head">
                          <strong>{step.display_name}</strong>
                          <span className="c4-kind-pill">{friendlyKindLabel(step.kind)}</span>
                        </div>
                        {step.summary && <div className="step-card-summary">{step.summary}</div>}
                        <div className="drawer-muted">
                          {Math.abs(step.distance)} {Math.abs(step.distance) === 1 ? 'step' : 'steps'} after
                          {step.via_verb ? ` · ${step.via_verb}` : ''}
                        </div>
                      </button>
                    ))}
                  </div>
                )}
              </div>
            </>
          )}
        </div>
      )}

      {activeTab === 'impact' && (
        <div role="tabpanel" aria-label="Blast Radius" className="inspector-panel">
          {!impactEligible && (
            <div className="drawer-section">
              <div className="drawer-muted">
                Blast radius analysis is available for business capabilities, components, functions,
                data models, and API endpoints.
              </div>
            </div>
          )}
          {impactEligible && impactLoading && (
            <div className="drawer-section">
              <div className="drawer-muted">Calculating blast radius…</div>
            </div>
          )}
          {impactEligible && impactError && (
            <div className="drawer-section">
              <div className="drawer-error" role="alert">
                {impactError}
              </div>
            </div>
          )}
          {impactEligible && impactData && (
            <>
              <div className="drawer-section">
                <div className="section-head-row">
                  <span className={`risk-pill risk-${impactData.risk_level}`}>
                    {friendlyRiskLabel(impactData.risk_level)}
                  </span>
                  <span className="drawer-muted">
                    {impactData.direct_caller_count} direct · {impactData.transitive_caller_count}{' '}
                    total impacted
                  </span>
                </div>
                <p className="explorer-summary-text">{impactData.risk_summary}</p>
              </div>

              {impactData.affected_capabilities.length > 0 && (
                <div className="drawer-section">
                  <h3>Affected Capabilities ({impactData.affected_capabilities.length})</h3>
                  <ul className="compact-list">
                    {impactData.affected_capabilities.map((cap) => (
                      <li key={cap.concept_iri}>
                        <strong>{cap.label}</strong> ({cap.affected_entity_count} impacted)
                        {cap.definition && <div className="drawer-muted">{cap.definition}</div>}
                      </li>
                    ))}
                  </ul>
                </div>
              )}

              {impactData.affected_endpoints.length > 0 && (
                <div className="drawer-section">
                  <h3>Affected API Endpoints ({impactData.affected_endpoints.length})</h3>
                  <div className="step-card-list">
                    {impactData.affected_endpoints.map((ep) => (
                      <button
                        key={ep.entity_iri}
                        type="button"
                        className="step-card"
                        onClick={() =>
                          onSelectNodeByIri({
                            id: ep.entity_iri,
                            label: ep.display_name,
                            kind: ep.entity_kind.toLowerCase(),
                            summary: ep.summary,
                            repo_path: ep.repo_path,
                          })
                        }
                      >
                        <div className="step-card-head">
                          <strong>{ep.display_name}</strong>
                          <span className="c4-kind-pill">
                            {friendlyKindLabel(ep.entity_kind, ep.entity_kind)}
                          </span>
                        </div>
                        {ep.summary && <div className="step-card-summary">{ep.summary}</div>}
                      </button>
                    ))}
                  </div>
                </div>
              )}

              {impactData.affected_modules.length > 0 && (
                <div className="drawer-section">
                  <h3>Affected Components ({impactData.affected_modules.length})</h3>
                  <ul className="compact-list">
                    {impactData.affected_modules.map((mod) => (
                      <li key={mod.module_iri}>
                        <strong>{mod.repo_path}</strong> ({mod.affected_entity_count} impacted)
                      </li>
                    ))}
                  </ul>
                </div>
              )}

              {impactData.direct_callers.length > 0 && (
                <div className="drawer-section">
                  <h3>Direct Callers ({impactData.direct_callers.length})</h3>
                  <div className="step-card-list">
                    {impactData.direct_callers.map((caller) => (
                      <button
                        key={caller.entity_iri}
                        type="button"
                        className="step-card"
                        onClick={() =>
                          onSelectNodeByIri({
                            id: caller.entity_iri,
                            label: caller.display_name,
                            kind: caller.entity_kind.toLowerCase(),
                            summary: caller.summary,
                            repo_path: caller.repo_path,
                          })
                        }
                      >
                        <div className="step-card-head">
                          <strong>{caller.display_name}</strong>
                          <span className="c4-kind-pill">
                            {friendlyKindLabel(caller.entity_kind, caller.entity_kind)}
                          </span>
                        </div>
                        <div className="drawer-muted">{caller.repo_path}</div>
                      </button>
                    ))}
                  </div>
                </div>
              )}

              {impactData.applicable_invariants.length > 0 && (
                <div className="drawer-section">
                  <h3>Active Guardrails ({impactData.applicable_invariants.length})</h3>
                  <ul className="compact-list">
                    {impactData.applicable_invariants.map((inv) => (
                      <li key={inv.shape_iri}>
                        {inv.messages.length > 0 ? inv.messages.join(' ') : inv.relative_file}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </>
          )}
        </div>
      )}

      {activeTab === 'code' && (
        <div role="tabpanel" aria-label="Code Peek" className="inspector-panel">
          {!concreteSourceEligible && (
            <div className="drawer-section">
              <div className="drawer-muted">
                Source preview is available for local components, functions, data models, databases,
                and API endpoints.
              </div>
            </div>
          )}
          {concreteSourceEligible && sourceLoading && (
            <div className="drawer-section">
              <div className="drawer-muted">Loading source snippet…</div>
            </div>
          )}
          {concreteSourceEligible && sourceError && (
            <div className="drawer-section">
              <div className="drawer-muted" role="status">
                {sourceError}
              </div>
            </div>
          )}
          {concreteSourceEligible && sourceData && (
            <div className="drawer-section">
              <div className="section-head-row">
                <code className="code-file-path">{sourceData.repo_path}</code>
                <span className="c4-kind-pill">{sourceData.language}</span>
              </div>
              <pre className="code-peek-pre" data-testid="code-peek-snippet">
                {sourceData.snippet.split('\n').map((line, idx) => {
                  const lineNo = sourceData.start_line + idx;
                  const isHighlighted =
                    lineNo >= sourceData.highlight_start_line &&
                    lineNo <= sourceData.highlight_end_line;
                  return (
                    <div
                      key={lineNo}
                      className={`code-line ${isHighlighted ? 'code-line-highlight' : ''}`}
                    >
                      <span className="code-line-no">{lineNo}</span>
                      <span className="code-line-text">{line}</span>
                    </div>
                  );
                })}
              </pre>
              {sourceData.truncated && (
                <div className="drawer-muted">Preview truncated to keep this panel readable.</div>
              )}
            </div>
          )}
        </div>
      )}
    </aside>
  );
}
