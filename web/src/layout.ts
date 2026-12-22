import { MarkerType, Position, type Edge, type Node } from '@xyflow/react';
import ELK from 'elkjs/lib/elk.bundled.js';
import { friendlyEdgeVerb, type StudioMode } from './audience';
import type {
  C4Level,
  EvaluatedPlanOperation,
  FlowEdge,
  HealthBadge,
  HierarchyEdge,
  HierarchyNode,
  ReconciliationPlanReport,
} from './types';

export const MAX_CANVAS_ITEMS = 149;
const MAX_NODES_WHEN_TRUNCATED = 70;
export const NODE_WIDTH = 280;
export const ARCHITECT_NODE_HEIGHT = 148;
export const EXPLORER_NODE_HEIGHT = 204;

export function nodeHeightForMode(mode: StudioMode): number {
  return mode === 'explorer' ? EXPLORER_NODE_HEIGHT : ARCHITECT_NODE_HEIGHT;
}

const elk = new ELK();

export type FlowRole = 'upstream' | 'focal' | 'downstream';

export interface C4NodeData extends Record<string, unknown> {
  node: HierarchyNode;
  level: C4Level;
  mode?: StudioMode;
  stepDistance?: number;
  flowRole?: FlowRole;
  inFlowView?: boolean;
  canDrillDown: boolean;
  sparqlHighlighted: boolean;
  selected: boolean;
  onDrillDown: (node: HierarchyNode) => void;
  onInspect: (node: HierarchyNode) => void;
}

export interface C4EdgeData extends Record<string, unknown> {
  edge: HierarchyEdge;
  forbiddenByPlan: boolean;
  requiredByPlan: boolean;
}

export interface LayoutResult {
  nodes: Array<Node<C4NodeData, 'c4Node'>>;
  edges: Array<Edge<C4EdgeData>>;
  truncated: boolean;
  hiddenNodeCount: number;
  hiddenEdgeCount: number;
}

const BADGE_PRIORITY: Record<HealthBadge, number> = {
  gate_failed: 5,
  drifted: 4,
  pending_change: 3,
  inferred: 2,
  curated: 1,
};

function enforceClientUnder150Cap(
  rawNodes: HierarchyNode[],
  rawEdges: HierarchyEdge[],
): {
  nodes: HierarchyNode[];
  edges: HierarchyEdge[];
  clientTruncated: boolean;
  clientHiddenNodes: number;
  clientHiddenEdges: number;
} {
  const dedupedNodesMap = new Map<string, HierarchyNode>();
  for (const n of rawNodes) {
    if (!dedupedNodesMap.has(n.id)) {
      dedupedNodesMap.set(n.id, n);
    }
  }
  const candidateNodes = Array.from(dedupedNodesMap.values()).sort((a, b) =>
    a.id.localeCompare(b.id),
  );

  const dedupedEdgesMap = new Map<string, HierarchyEdge>();
  for (const e of rawEdges) {
    if (!dedupedEdgesMap.has(e.id)) {
      dedupedEdgesMap.set(e.id, e);
    }
  }
  const candidateEdges = Array.from(dedupedEdgesMap.values()).sort((a, b) =>
    a.id.localeCompare(b.id),
  );

  if (candidateNodes.length + candidateEdges.length <= MAX_CANVAS_ITEMS) {
    return {
      nodes: candidateNodes,
      edges: candidateEdges,
      clientTruncated: false,
      clientHiddenNodes: 0,
      clientHiddenEdges: 0,
    };
  }

  const degree = new Map<string, number>();
  for (const e of candidateEdges) {
    degree.set(e.source, (degree.get(e.source) ?? 0) + Math.max(1, e.weight));
    degree.set(e.target, (degree.get(e.target) ?? 0) + Math.max(1, e.weight));
  }

  const scoreNode = (n: HierarchyNode): number => {
    let score = n.in_parent_scope ? 10 : 0;
    for (const b of n.badges) {
      score += BADGE_PRIORITY[b] ?? 0;
    }
    return score;
  };

  const rankedNodes = [...candidateNodes].sort((a, b) => {
    const diff = scoreNode(b) - scoreNode(a);
    if (diff !== 0) return diff;
    const degDiff = (degree.get(b.id) ?? 0) - (degree.get(a.id) ?? 0);
    if (degDiff !== 0) return degDiff;
    return a.id.localeCompare(b.id);
  });

  const keptNodes = rankedNodes
    .slice(0, Math.min(MAX_NODES_WHEN_TRUNCATED, rankedNodes.length))
    .sort((a, b) => a.id.localeCompare(b.id));
  const keptIds = new Set(keptNodes.map((n) => n.id));

  const incidentEdges = candidateEdges
    .filter((e) => keptIds.has(e.source) && keptIds.has(e.target))
    .sort((a, b) => {
      const tier = (e: HierarchyEdge): number => {
        if (
          e.kind === 'communicates_via' ||
          e.kind === 'planned_require' ||
          e.kind === 'planned_forbid'
        ) {
          return 3;
        }
        return e.confidence === 'resolved' ? 2 : 1;
      };
      const tierDiff = tier(b) - tier(a);
      if (tierDiff !== 0) return tierDiff;
      if (b.weight !== a.weight) return b.weight - a.weight;
      return a.id.localeCompare(b.id);
    });

  const maxEdges = Math.max(0, MAX_CANVAS_ITEMS - keptNodes.length);
  const keptEdges = incidentEdges.slice(0, maxEdges).sort((a, b) => a.id.localeCompare(b.id));

  return {
    nodes: keptNodes,
    edges: keptEdges,
    clientTruncated: true,
    clientHiddenNodes: Math.max(0, candidateNodes.length - keptNodes.length),
    clientHiddenEdges: Math.max(0, candidateEdges.length - keptEdges.length),
  };
}

function edgeMatchesPlanOp(edge: HierarchyEdge, op: EvaluatedPlanOperation): boolean {
  const srcCandidates = [op.relation_source, op.resolved_source_iri].filter(
    (v): v is string => Boolean(v),
  );
  const dstCandidates = [op.relation_target, op.resolved_target_iri].filter(
    (v): v is string => Boolean(v),
  );
  const matchesEndpoint = (edgeEndpoint: string, candidates: string[]) =>
    candidates.some(
      (c) =>
        edgeEndpoint === c ||
        edgeEndpoint === `urn:grafr:entity:${c}` ||
        edgeEndpoint.startsWith(`urn:grafr:entity:${c}#`) ||
        edgeEndpoint.startsWith(`${c}#`),
    );

  if (matchesEndpoint(edge.source, srcCandidates) && matchesEndpoint(edge.target, dstCandidates)) {
    return true;
  }
  return Boolean(
    op.violating_relations?.some(
      (vr) => vr.source_iri === edge.source && vr.target_iri === edge.target,
    ),
  );
}

export async function computeDeterministicC4Layout(params: {
  level: C4Level;
  mode?: StudioMode;
  nodes: HierarchyNode[];
  edges: HierarchyEdge[];
  serverTruncated: boolean;
  serverHiddenNodes: number;
  serverHiddenEdges: number;
  plan: ReconciliationPlanReport | null;
  highlightedIris: Set<string>;
  selectedNodeId: string | null;
  onDrillDown: (node: HierarchyNode) => void;
  onInspect: (node: HierarchyNode) => void;
}): Promise<LayoutResult> {
  const mode: StudioMode = params.mode ?? 'architect';
  const nodeHeight = nodeHeightForMode(mode);
  const {
    nodes: cappedNodes,
    edges: cappedEdges,
    clientTruncated,
    clientHiddenNodes,
    clientHiddenEdges,
  } = enforceClientUnder150Cap(params.nodes, params.edges);

  const allPlanOps = params.plan
    ? [...params.plan.unsatisfied_operations, ...params.plan.satisfied_operations]
    : [];
  const forbidOps = allPlanOps.filter((op) => op.kind === 'forbid_relation');
  const requireRelOps = allPlanOps.filter((op) => op.kind === 'require_relation');

  const elkGraph = {
    id: 'grafr-c4-root',
    layoutOptions: {
      'elk.algorithm': 'layered',
      'elk.direction': 'DOWN',
      'elk.layered.considerModelOrder.strategy': 'NODES_AND_PORTS',
      'elk.layered.crossingMinimization.forceNodeModelOrder': 'true',
      'elk.spacing.nodeNode': '56',
      'elk.layered.spacing.nodeNodeBetweenLayers': '88',
      'elk.padding': '[top=32,left=32,bottom=32,right=32]',
    },
    children: cappedNodes.map((n, index) => ({
      id: n.id,
      width: NODE_WIDTH,
      height: nodeHeight,
      layoutOptions: {
        'org.eclipse.elk.portConstraints': 'FIXED_ORDER',
      },
      ports: [
        { id: `${n.id}::in`, properties: { 'port.side': 'NORTH', 'port.index': '0' } },
        { id: `${n.id}::out`, properties: { 'port.side': 'SOUTH', 'port.index': String(index) } },
      ],
    })),
    edges: cappedEdges.map((e) => ({
      id: e.id,
      sources: [`${e.source}::out`],
      targets: [`${e.target}::in`],
    })),
  };

  const laidOut = await elk.layout(elkGraph);
  const posById = new Map<string, { x: number; y: number }>();
  for (const child of laidOut.children ?? []) {
    posById.set(child.id, { x: child.x ?? 0, y: child.y ?? 0 });
  }

  const rfNodes: Array<Node<C4NodeData, 'c4Node'>> = cappedNodes.map((node, idx) => {
    const pos = posById.get(node.id) ?? {
      x: (idx % 4) * (NODE_WIDTH + 56),
      y: Math.floor(idx / 4) * (nodeHeight + 88),
    };
    const canDrillDown =
      (params.level === 1 &&
        (Boolean(node.has_child_concepts) || Boolean(node.drilldown_parent))) ||
      (params.level === 2 &&
        Boolean(node.drilldown_parent) &&
        (node.kind === 'module' ||
          node.kind === 'planned_module' ||
          node.kind === 'planned_entity'));

    let sparqlHighlighted = params.highlightedIris.has(node.id);
    if (
      !sparqlHighlighted &&
      params.level === 2 &&
      (node.kind === 'module' || node.kind === 'planned_module')
    ) {
      const entityPrefix = `${node.id}#`;
      for (const iri of params.highlightedIris) {
        if (iri.startsWith(entityPrefix)) {
          sparqlHighlighted = true;
          break;
        }
      }
    }

    return {
      id: node.id,
      type: 'c4Node',
      position: pos,
      width: NODE_WIDTH,
      height: nodeHeight,
      handles: [
        {
          type: 'target',
          position: Position.Top,
          x: NODE_WIDTH / 2 - 4,
          y: 0,
          width: 8,
          height: 8,
        },
        {
          type: 'source',
          position: Position.Bottom,
          x: NODE_WIDTH / 2 - 4,
          y: nodeHeight - 8,
          width: 8,
          height: 8,
        },
      ],
      data: {
        node,
        level: params.level,
        mode,
        canDrillDown,
        sparqlHighlighted,
        selected: params.selectedNodeId === node.id,
        onDrillDown: params.onDrillDown,
        onInspect: params.onInspect,
      },
    };
  });

  const rfEdges: Array<Edge<C4EdgeData>> = cappedEdges.map((edge) => {
    const isHeuristic = edge.confidence.toLowerCase() === 'heuristic';
    const isContract = edge.kind === 'communicates_via';
    const isPlannedRequire = edge.kind === 'planned_require';
    const isPlannedForbid = edge.kind === 'planned_forbid';
    const isPlannedConfidence = edge.confidence.toLowerCase() === 'planned';
    const forbiddenByPlan = isPlannedForbid || forbidOps.some((op) => edgeMatchesPlanOp(edge, op));
    const requiredByPlan = isPlannedRequire || requireRelOps.some((op) => edgeMatchesPlanOp(edge, op));

    let stroke = '#64748b';
    let strokeDasharray: string | undefined;
    if (forbiddenByPlan) {
      stroke = '#ef4444';
      strokeDasharray = '6 4';
    } else if (requiredByPlan) {
      stroke = '#3b82f6';
      if (isPlannedRequire || isPlannedConfidence) {
        strokeDasharray = '6 4';
      }
    } else if (isContract) {
      stroke = '#a855f7';
    } else if (isHeuristic) {
      stroke = '#38bdf8';
      strokeDasharray = '6 4';
    }

    const labelParts: string[] =
      mode === 'explorer' ? [friendlyEdgeVerb(edge.kind)] : [edge.kind];
    if (isHeuristic) {
      labelParts.push(mode === 'explorer' ? 'suggested' : 'heuristic');
    }
    if (forbiddenByPlan) {
      labelParts.push(mode === 'explorer' ? 'remove' : 'FORBIDDEN');
    } else if (requiredByPlan) {
      labelParts.push(mode === 'explorer' ? 'planned' : 'REQUIRED');
    }
    if (edge.weight > 1) {
      labelParts.push(`×${edge.weight}`);
    }

    return {
      id: edge.id,
      source: edge.source,
      target: edge.target,
      label: labelParts.join(' · '),
      animated: forbiddenByPlan,
      markerEnd: {
        type: MarkerType.ArrowClosed,
        color: stroke,
      },
      style: {
        stroke,
        strokeWidth: forbiddenByPlan || isPlannedRequire || isContract ? 2.4 : 1.7,
        strokeDasharray,
      },
      data: {
        edge,
        forbiddenByPlan,
        requiredByPlan,
      },
    };
  });

  return {
    nodes: rfNodes,
    edges: rfEdges,
    truncated: params.serverTruncated || clientTruncated,
    hiddenNodeCount: params.serverHiddenNodes + clientHiddenNodes,
    hiddenEdgeCount: params.serverHiddenEdges + clientHiddenEdges,
  };
}

function inferFlowRoleMap(
  nodes: Array<HierarchyNode & { step_distance: number }>,
  edges: HierarchyEdge[],
  focalIri: string,
): Map<string, FlowRole> {
  const roles = new Map<string, FlowRole>();
  const hasNegative = nodes.some((n) => n.step_distance < 0);

  if (hasNegative) {
    for (const n of nodes) {
      if (n.id === focalIri || n.step_distance === 0) {
        roles.set(n.id, 'focal');
      } else if (n.step_distance < 0) {
        roles.set(n.id, 'upstream');
      } else {
        roles.set(n.id, 'downstream');
      }
    }
    return roles;
  }

  // Fallback when upstream distances are unsigned: reverse-BFS from focalIri.
  const incoming = new Map<string, string[]>();
  for (const e of edges) {
    const list = incoming.get(e.target) ?? [];
    list.push(e.source);
    incoming.set(e.target, list);
  }
  const upstreamSet = new Set<string>();
  const queue = [focalIri];
  while (queue.length > 0) {
    const curr = queue.shift()!;
    for (const prev of incoming.get(curr) ?? []) {
      if (prev !== focalIri && !upstreamSet.has(prev)) {
        upstreamSet.add(prev);
        queue.push(prev);
      }
    }
  }

  for (const n of nodes) {
    if (n.id === focalIri || n.step_distance === 0) {
      roles.set(n.id, 'focal');
    } else if (upstreamSet.has(n.id)) {
      roles.set(n.id, 'upstream');
    } else {
      roles.set(n.id, 'downstream');
    }
  }
  return roles;
}

export async function computeDeterministicFlowLayout(params: {
  nodes: Array<HierarchyNode & { step_distance: number }>;
  edges: FlowEdge[];
  focalIri: string;
  mode: StudioMode;
  serverTruncated: boolean;
  serverHiddenNodes: number;
  serverHiddenEdges: number;
  plan: ReconciliationPlanReport | null;
  selectedNodeId: string | null;
  onDrillDown: (node: HierarchyNode) => void;
  onInspect: (node: HierarchyNode) => void;
}): Promise<LayoutResult> {
  const stepById = new Map<string, number>();
  for (const n of params.nodes) {
    stepById.set(n.id, n.step_distance);
  }
  const verbByEdgeId = new Map<string, string>();
  for (const e of params.edges) {
    verbByEdgeId.set(e.id, e.verb_label);
  }

  const {
    nodes: cappedNodes,
    edges: cappedEdges,
    clientTruncated,
    clientHiddenNodes,
    clientHiddenEdges,
  } = enforceClientUnder150Cap(params.nodes, params.edges);

  const flowRoleMap = inferFlowRoleMap(params.nodes, cappedEdges, params.focalIri);

  const allPlanOps = params.plan
    ? [...params.plan.unsatisfied_operations, ...params.plan.satisfied_operations]
    : [];
  const forbidOps = allPlanOps.filter((op) => op.kind === 'forbid_relation');
  const requireRelOps = allPlanOps.filter((op) => op.kind === 'require_relation');

  const nodeHeight = nodeHeightForMode(params.mode);
  const elkGraph = {
    id: 'grafr-flow-root',
    layoutOptions: {
      'elk.algorithm': 'layered',
      'elk.direction': 'RIGHT',
      'elk.layered.considerModelOrder.strategy': 'NODES_AND_PORTS',
      'elk.layered.crossingMinimization.forceNodeModelOrder': 'true',
      'elk.spacing.nodeNode': '56',
      'elk.layered.spacing.nodeNodeBetweenLayers': '104',
      'elk.padding': '[top=32,left=32,bottom=32,right=32]',
    },
    children: cappedNodes.map((n, index) => ({
      id: n.id,
      width: NODE_WIDTH,
      height: nodeHeight,
      layoutOptions: {
        'org.eclipse.elk.portConstraints': 'FIXED_ORDER',
      },
      ports: [
        { id: `${n.id}::in`, properties: { 'port.side': 'WEST', 'port.index': '0' } },
        { id: `${n.id}::out`, properties: { 'port.side': 'EAST', 'port.index': String(index) } },
      ],
    })),
    edges: cappedEdges.map((e) => ({
      id: e.id,
      sources: [`${e.source}::out`],
      targets: [`${e.target}::in`],
    })),
  };

  const laidOut = await elk.layout(elkGraph);
  const posById = new Map<string, { x: number; y: number }>();
  for (const child of laidOut.children ?? []) {
    posById.set(child.id, { x: child.x ?? 0, y: child.y ?? 0 });
  }

  const rfNodes: Array<Node<C4NodeData, 'c4Node'>> = cappedNodes.map((node, idx) => {
    const pos = posById.get(node.id) ?? {
      x: Math.floor(idx / 4) * (NODE_WIDTH + 104),
      y: (idx % 4) * (nodeHeight + 56),
    };
    const flowRole = flowRoleMap.get(node.id) ?? 'downstream';
    return {
      id: node.id,
      type: 'c4Node',
      position: pos,
      width: NODE_WIDTH,
      height: nodeHeight,
      handles: [
        {
          type: 'target',
          position: Position.Left,
          x: 0,
          y: nodeHeight / 2 - 4,
          width: 8,
          height: 8,
        },
        {
          type: 'source',
          position: Position.Right,
          x: NODE_WIDTH - 8,
          y: nodeHeight / 2 - 4,
          width: 8,
          height: 8,
        },
      ],
      data: {
        node,
        level: 3,
        mode: params.mode,
        stepDistance: stepById.get(node.id) ?? 0,
        flowRole,
        inFlowView: true,
        canDrillDown: false,
        sparqlHighlighted: false,
        selected: params.selectedNodeId === node.id,
        onDrillDown: params.onDrillDown,
        onInspect: params.onInspect,
      },
    };
  });

  const rfEdges: Array<Edge<C4EdgeData>> = cappedEdges.map((edge) => {
    const isHeuristic = edge.confidence.toLowerCase() === 'heuristic';
    const isContract = edge.kind === 'communicates_via';
    const isPlannedRequire = edge.kind === 'planned_require';
    const isPlannedForbid = edge.kind === 'planned_forbid';
    const forbiddenByPlan = isPlannedForbid || forbidOps.some((op) => edgeMatchesPlanOp(edge, op));
    const requiredByPlan = isPlannedRequire || requireRelOps.some((op) => edgeMatchesPlanOp(edge, op));

    let stroke = '#64748b';
    let strokeDasharray: string | undefined;
    if (forbiddenByPlan) {
      stroke = '#ef4444';
      strokeDasharray = '6 4';
    } else if (requiredByPlan) {
      stroke = '#3b82f6';
      strokeDasharray = '6 4';
    } else if (isContract) {
      stroke = '#a855f7';
    } else if (isHeuristic) {
      stroke = '#38bdf8';
      strokeDasharray = '6 4';
    }

    const baseLabel =
      params.mode === 'explorer'
        ? verbByEdgeId.get(edge.id) || friendlyEdgeVerb(edge.kind)
        : edge.kind;
    const labelParts: string[] = [baseLabel];
    if (isHeuristic) {
      labelParts.push(params.mode === 'explorer' ? 'suggested' : 'heuristic');
    }
    if (forbiddenByPlan) {
      labelParts.push(params.mode === 'explorer' ? 'remove' : 'FORBIDDEN');
    } else if (requiredByPlan) {
      labelParts.push(params.mode === 'explorer' ? 'planned' : 'REQUIRED');
    }

    return {
      id: edge.id,
      source: edge.source,
      target: edge.target,
      label: labelParts.join(' · '),
      animated: forbiddenByPlan,
      markerEnd: {
        type: MarkerType.ArrowClosed,
        color: stroke,
      },
      style: {
        stroke,
        strokeWidth: forbiddenByPlan || isPlannedRequire || isContract ? 2.4 : 1.9,
        strokeDasharray,
      },
      data: {
        edge,
        forbiddenByPlan,
        requiredByPlan,
      },
    };
  });

  return {
    nodes: rfNodes,
    edges: rfEdges,
    truncated: params.serverTruncated || clientTruncated,
    hiddenNodeCount: params.serverHiddenNodes + clientHiddenNodes,
    hiddenEdgeCount: params.serverHiddenEdges + clientHiddenEdges,
  };
}
