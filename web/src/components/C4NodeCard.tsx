import { Handle, Position, type Node, type NodeProps } from '@xyflow/react';
import { memo } from 'react';
import {
  displayNodeName,
  friendlyBadgeExplanation,
  friendlyBadgeLabel,
  friendlyDiffLabel,
  friendlyKindLabel,
} from '../audience';
import type { C4NodeData } from '../layout';
import type { HealthBadge } from '../types';

const BADGE_LABELS: Record<HealthBadge, string> = {
  curated: 'Curated',
  inferred: 'Inferred',
  pending_change: 'Pending Change',
  drifted: 'Drifted',
  gate_failed: 'Gate Failed',
};

const FLOW_ROLE_LABELS = {
  upstream: 'Upstream',
  focal: 'Focus',
  downstream: 'Downstream',
} as const;

function formatKindLabel(kind: string, entityKind?: string): string {
  if (entityKind) {
    return entityKind;
  }
  return kind
    .split('_')
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(' ');
}

function areC4NodePropsEqual(
  prev: NodeProps<Node<C4NodeData, 'c4Node'>>,
  next: NodeProps<Node<C4NodeData, 'c4Node'>>,
): boolean {
  return (
    prev.id === next.id &&
    prev.type === next.type &&
    prev.data.node === next.data.node &&
    prev.data.mode === next.data.mode &&
    prev.data.flowRole === next.data.flowRole &&
    prev.data.inFlowView === next.data.inFlowView &&
    prev.data.canDrillDown === next.data.canDrillDown &&
    prev.data.sparqlHighlighted === next.data.sparqlHighlighted &&
    prev.data.selected === next.data.selected &&
    prev.data.stepDistance === next.data.stepDistance &&
    prev.data.level === next.data.level
  );
}

export const C4NodeCard = memo(function C4NodeCard({
  data,
}: NodeProps<Node<C4NodeData, 'c4Node'>>) {
  const {
    node,
    mode = 'architect',
    flowRole,
    inFlowView = false,
    canDrillDown,
    sparqlHighlighted,
    selected,
    onDrillDown,
    onInspect,
  } = data;

  const isExplorer = mode === 'explorer';
  const classNames = ['c4-node-card', `c4-kind-${node.kind}`];
  if (isExplorer) {
    classNames.push('c4-node-explorer');
  }
  if (flowRole) {
    classNames.push(`c4-flow-${flowRole}`);
  }
  if (sparqlHighlighted) {
    classNames.push('c4-node-sparql-match');
  }
  if (selected) {
    classNames.push('c4-node-selected');
  }
  if (!node.in_parent_scope) {
    classNames.push('c4-node-external-scope');
  }
  if (node.diff_status) {
    classNames.push(`c4-diff-${node.diff_status}`);
  }

  const targetPos = inFlowView ? Position.Left : Position.Top;
  const sourcePos = inFlowView ? Position.Right : Position.Bottom;
  const titleText = isExplorer ? displayNodeName(node) : node.label;

  return (
    <div
      className={classNames.join(' ')}
      data-testid={`c4-node-${node.id}`}
      data-node-id={node.id}
      data-node-kind={node.kind}
      data-flow-role={flowRole ?? undefined}
      data-sparql-highlighted={sparqlHighlighted ? 'true' : 'false'}
      onDoubleClick={(e) => {
        e.stopPropagation();
        if (inFlowView) {
          onInspect(node);
        } else if (canDrillDown) {
          onDrillDown(node);
        } else {
          onInspect(node);
        }
      }}
    >
      <Handle type="target" position={targetPos} className="c4-handle" />

      <div className="c4-node-top">
        <span className="c4-kind-pill">
          {isExplorer
            ? friendlyKindLabel(node.kind, node.entity_kind)
            : formatKindLabel(node.kind, node.entity_kind)}
        </span>
        {flowRole && (
          <span className={`c4-flow-pill c4-flow-pill-${flowRole}`}>
            {FLOW_ROLE_LABELS[flowRole]}
          </span>
        )}
        {!isExplorer && node.language && <span className="c4-lang-pill">{node.language}</span>}
        {sparqlHighlighted && <span className="c4-match-pill">SPARQL Match</span>}
        {node.diff_status && (
          <span
            className={`c4-diff-pill c4-diff-pill-${node.diff_status}`}
            data-testid={`diff-badge-${node.id}`}
            data-diff-status={node.diff_status}
          >
            {friendlyDiffLabel(node.diff_status)}
          </span>
        )}
      </div>

      <div className="c4-node-title" title={isExplorer ? titleText : node.id}>
        {titleText}
      </div>

      {isExplorer ? (
        node.summary && <div className="c4-node-summary">{node.summary}</div>
      ) : (
        node.signature && (
          <div className="c4-node-signature" title={node.signature}>
            {node.signature}
          </div>
        )
      )}

      {(node.member_module_count > 0 || node.member_entity_count > 0) && (
        <div className="c4-node-counts">
          {node.member_module_count > 0 && (
            <span>
              {node.member_module_count}{' '}
              {isExplorer
                ? node.member_module_count === 1
                  ? 'component'
                  : 'components'
                : 'modules'}
            </span>
          )}
          {node.member_entity_count > 0 && (
            <span>
              {node.member_entity_count}{' '}
              {isExplorer
                ? node.member_entity_count === 1
                  ? 'item'
                  : 'items'
                : 'entities'}
            </span>
          )}
        </div>
      )}

      {node.badges.length > 0 && (
        <div className="c4-badge-row" aria-label="Health badges">
          {node.badges.map((badge) => (
            <span
              key={badge}
              className={`c4-badge c4-badge-${badge}`}
              data-badge={badge}
              title={isExplorer ? friendlyBadgeExplanation(badge) : undefined}
            >
              {isExplorer ? friendlyBadgeLabel(badge) : (BADGE_LABELS[badge] ?? badge)}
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
          {isExplorer ? 'Details' : 'Inspect'}
        </button>
        {canDrillDown && !inFlowView && (
          <button
            type="button"
            className="c4-btn-primary"
            onClick={(e) => {
              e.stopPropagation();
              onDrillDown(node);
            }}
          >
            {isExplorer ? 'Explore Inside' : 'Drill Down'}
          </button>
        )}
      </div>

      <Handle type="source" position={sourcePos} className="c4-handle" />
    </div>
  );
}, areC4NodePropsEqual);
