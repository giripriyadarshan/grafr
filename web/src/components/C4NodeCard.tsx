import { Handle, Position, type Node, type NodeProps } from '@xyflow/react';
import type { C4NodeData } from '../layout';
import type { HealthBadge } from '../types';

const BADGE_LABELS: Record<HealthBadge, string> = {
  curated: 'Curated',
  inferred: 'Inferred',
  pending_change: 'Pending Change',
  drifted: 'Drifted',
  gate_failed: 'Gate Failed',
};

function formatKindLabel(kind: string, entityKind?: string): string {
  if (entityKind) {
    return entityKind;
  }
  return kind
    .split('_')
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(' ');
}

export function C4NodeCard({ data }: NodeProps<Node<C4NodeData, 'c4Node'>>) {
  const { node, canDrillDown, sparqlHighlighted, selected, onDrillDown, onInspect } = data;

  const classNames = ['c4-node-card', `c4-kind-${node.kind}`];
  if (sparqlHighlighted) {
    classNames.push('c4-node-sparql-match');
  }
  if (selected) {
    classNames.push('c4-node-selected');
  }
  if (!node.in_parent_scope) {
    classNames.push('c4-node-external-scope');
  }

  return (
    <div
      className={classNames.join(' ')}
      data-testid={`c4-node-${node.id}`}
      data-node-id={node.id}
      data-node-kind={node.kind}
      data-sparql-highlighted={sparqlHighlighted ? 'true' : 'false'}
      onDoubleClick={(e) => {
        e.stopPropagation();
        if (canDrillDown) {
          onDrillDown(node);
        } else {
          onInspect(node);
        }
      }}
    >
      <Handle type="target" position={Position.Top} className="c4-handle" />

      <div className="c4-node-top">
        <span className="c4-kind-pill">{formatKindLabel(node.kind, node.entity_kind)}</span>
        {node.language && <span className="c4-lang-pill">{node.language}</span>}
        {sparqlHighlighted && <span className="c4-match-pill">SPARQL Match</span>}
      </div>

      <div className="c4-node-title" title={node.id}>
        {node.label}
      </div>

      {node.signature && (
        <div className="c4-node-signature" title={node.signature}>
          {node.signature}
        </div>
      )}

      {(node.member_module_count > 0 || node.member_entity_count > 0) && (
        <div className="c4-node-counts">
          {node.member_module_count > 0 && <span>{node.member_module_count} modules</span>}
          {node.member_entity_count > 0 && <span>{node.member_entity_count} entities</span>}
        </div>
      )}

      {node.badges.length > 0 && (
        <div className="c4-badge-row" aria-label="Health badges">
          {node.badges.map((badge) => (
            <span
              key={badge}
              className={`c4-badge c4-badge-${badge}`}
              data-badge={badge}
            >
              {BADGE_LABELS[badge] ?? badge}
            </span>
          ))}
        </div>
      )}

      <div className="c4-node-actions nodrag nopan">
        <button
          type="button"
          className="c4-btn-secondary"
          onClick={(e) => {
            e.stopPropagation();
            onInspect(node);
          }}
        >
          Inspect
        </button>
        {canDrillDown && (
          <button
            type="button"
            className="c4-btn-primary"
            onClick={(e) => {
              e.stopPropagation();
              onDrillDown(node);
            }}
          >
            Drill Down
          </button>
        )}
      </div>

      <Handle type="source" position={Position.Bottom} className="c4-handle" />
    </div>
  );
}
