import type {
  C4Level,
  HierarchyEdge,
  HierarchyNode,
  NeighborhoodResponse,
} from '../types';

interface NeighborhoodInspectorProps {
  level: C4Level;
  selectedNode: HierarchyNode | null;
  selectedEdge: HierarchyEdge | null;
  neighborhood: NeighborhoodResponse | null;
  neighborhoodHops: number;
  loading: boolean;
  error: string | null;
  onChangeHops: (hops: number) => void;
  onFocusEntity: (iri: string) => void;
  onForbidEdge?: (edge: HierarchyEdge) => void;
  onPromoteTarget?: (iri: string) => void;
  onRejectTarget?: (iri: string) => void;
  onClose: () => void;
}

export function NeighborhoodInspector({
  level,
  selectedNode,
  selectedEdge,
  neighborhood,
  neighborhoodHops,
  loading,
  error,
  onChangeHops,
  onFocusEntity,
  onForbidEdge,
  onPromoteTarget,
  onRejectTarget,
  onClose,
}: NeighborhoodInspectorProps) {
  if (!selectedNode && !selectedEdge) {
    return null;
  }

  return (
    <aside className="studio-drawer" data-testid="neighborhood-inspector">
      <div className="drawer-header">
        <h2>{selectedNode ? `Inspector: ${selectedNode.label}` : 'Relation Inspector'}</h2>
        <button type="button" className="c4-btn-secondary" onClick={onClose}>
          Close
        </button>
      </div>

      {selectedEdge && (
        <div className="drawer-section">
          <div className="kv-row">
            <strong>Kind:</strong> <span>{selectedEdge.kind}</span>
          </div>
          <div className="kv-row">
            <strong>Confidence:</strong> <span>{selectedEdge.confidence}</span>
          </div>
          <div className="kv-row">
            <strong>From:</strong> <code>{selectedEdge.source}</code>
          </div>
          <div className="kv-row">
            <strong>To:</strong> <code>{selectedEdge.target}</code>
          </div>
          {onForbidEdge && (
            <button
              type="button"
              className="c4-btn-danger"
              onClick={() => onForbidEdge(selectedEdge)}
            >
              Mark as ForbidRelation
            </button>
          )}
        </div>
      )}

      {selectedNode && (
        <>
          <div className="drawer-section">
            <div className="kv-row">
              <strong>IRI:</strong> <code>{selectedNode.id}</code>
            </div>
            {selectedNode.repo_path && (
              <div className="kv-row">
                <strong>Path:</strong> <code>{selectedNode.repo_path}</code>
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

            <div className="button-bar">
              <button
                type="button"
                className={neighborhoodHops === 1 ? 'c4-btn-primary' : 'c4-btn-secondary'}
                onClick={() => onChangeHops(1)}
              >
                1 Hop
              </button>
              <button
                type="button"
                className={neighborhoodHops === 2 ? 'c4-btn-primary' : 'c4-btn-secondary'}
                onClick={() => onChangeHops(2)}
              >
                2 Hops
              </button>
              {level === 3 && selectedNode.kind !== 'planned_entity' && (
                <button
                  type="button"
                  className="c4-btn-primary"
                  onClick={() => onFocusEntity(selectedNode.id)}
                >
                  Focus Canvas
                </button>
              )}
            </div>

            {(onPromoteTarget || onRejectTarget) &&
              (selectedNode.badges.includes('inferred') ||
                selectedNode.curation_state === 'inferred') && (
                <div className="button-bar">
                  {onPromoteTarget && (
                    <button
                      type="button"
                      className="c4-btn-primary"
                      onClick={() => onPromoteTarget(selectedNode.id)}
                    >
                      Promote to Curated
                    </button>
                  )}
                  {onRejectTarget && (
                    <button
                      type="button"
                      className="c4-btn-danger"
                      onClick={() => onRejectTarget(selectedNode.id)}
                    >
                      Reject Inferred
                    </button>
                  )}
                </div>
              )}
          </div>

          {loading && <div className="drawer-muted">Loading architectural neighborhood…</div>}
          {error && <div className="drawer-error">{error}</div>}

          {neighborhood && (
            <>
              {neighborhood.shacl_violations.length > 0 && (
                <div className="drawer-section">
                  <h3>SHACL Violations ({neighborhood.shacl_violations.length})</h3>
                  <ul className="compact-list">
                    {neighborhood.shacl_violations.map((v, i) => (
                      <li key={`${v.focus_node}-${i}`} className="violation-item">
                        <strong>{v.severity}:</strong> {v.message} (<code>{v.focus_node}</code>)
                      </li>
                    ))}
                  </ul>
                </div>
              )}

              {neighborhood.contract_links.length > 0 && (
                <div className="drawer-section">
                  <h3>Cross-Language Contract Links ({neighborhood.contract_links.length})</h3>
                  <ul className="compact-list">
                    {neighborhood.contract_links.map((cl, i) => (
                      <li key={`${cl.source_iri}-${cl.target_iri}-${i}`}>
                        <code>{cl.source_iri}</code> → <code>{cl.target_iri}</code> (
                        {cl.shared_contract_keys.join(', ')})
                      </li>
                    ))}
                  </ul>
                </div>
              )}

              {neighborhood.entities.length > 0 && (
                <div className="drawer-section">
                  <h3>
                    {neighborhood.hops}-Hop Entities ({neighborhood.entities.length})
                  </h3>
                  <ul className="compact-list">
                    {neighborhood.entities.map((ent) => (
                      <li key={ent.entity_iri}>
                        <div>
                          <strong>{ent.qualified_name}</strong>{' '}
                          <span className="muted-inline">({ent.entity_kind})</span>
                        </div>
                        {ent.semantic_bindings.map((b) => (
                          <div key={b.binding_iri} className="binding-inline">
                            <span>
                              Bound to <strong>{b.concept_pref_label ?? b.concept_iri}</strong> (
                              {b.curation_state}, {b.drift_state})
                            </span>
                            {b.curation_state === 'inferred' && onPromoteTarget && (
                              <button
                                type="button"
                                className="c4-btn-secondary"
                                onClick={() => onPromoteTarget(ent.entity_iri)}
                              >
                                Promote
                              </button>
                            )}
                          </div>
                        ))}
                      </li>
                    ))}
                  </ul>
                </div>
              )}

              {neighborhood.active_change_operations.length > 0 && (
                <div className="drawer-section">
                  <h3>
                    Active Change Operations ({neighborhood.active_change_operations.length})
                  </h3>
                  <ul className="compact-list">
                    {neighborhood.active_change_operations.map((op) => (
                      <li key={op.operation_iri}>
                        <strong>{op.kind}</strong>: {op.message}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </>
          )}
        </>
      )}
    </aside>
  );
}
