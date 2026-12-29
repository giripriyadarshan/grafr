import { MarkerType, Position, type Edge, type Node } from '@xyflow/react';
import { displayNodeName, friendlyBadgeLabel, friendlyEdgeVerb, type StudioMode } from './audience';
import type { ElkWorkerRequest, ElkWorkerResponse } from './elkWorker';
import { isStaticPortalMode } from './staticApi';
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
const LAYOUT_CACHE_LIMIT = 32;
export const NODE_WIDTH = 280;
export const ARCHITECT_NODE_HEIGHT = 148;
export const EXPLORER_NODE_HEIGHT = 204;

export function nodeHeightForMode(mode: StudioMode): number {
  return mode === 'explorer' ? EXPLORER_NODE_HEIGHT : ARCHITECT_NODE_HEIGHT;
}

const ARCHITECT_BADGE_LABELS: Record<HealthBadge, string> = {
  curated: 'Curated',
  inferred: 'Inferred',
  pending_change: 'Pending Change',
  drifted: 'Drifted',
  gate_failed: 'Gate Failed',
};

export function estimateC4NodeHeight(params: {
  node: HierarchyNode;
  mode: StudioMode;
  flowRole?: FlowRole;
}): number {
  const { node, mode } = params;
  const isExplorer = mode === 'explorer';
  const paddingV = isExplorer ? 24 : 20;
  const borderV = 3;
  const rowGap = isExplorer ? 6 : 5;
  const fontBufferV = 12;

  let rowCount = 0;
  let rowsHeight = 0;

  // Row 1: .c4-node-top (single non-wrapping pill strip).
  rowCount += 1;
  rowsHeight += 22;

  // Row 2: .c4-node-title (13px bold, line-height 1.35, clamped to 2 lines).
  const titleText = isExplorer ? displayNodeName(node) : node.label;
  const titleLines = !titleText.includes('\n') && titleText.length <= 30 ? 1 : 2;
  rowCount += 1;
  rowsHeight += titleLines * 18;

  // Row 3: .c4-node-summary (Explorer) or .c4-node-signature (Architect), clamped to 2 lines.
  if (isExplorer && node.summary) {
    const summaryLines = !node.summary.includes('\n') && node.summary.length <= 36 ? 1 : 2;
    rowCount += 1;
    rowsHeight += summaryLines * 16;
  } else if (!isExplorer && node.signature) {
    const sigLines = !node.signature.includes('\n') && node.signature.length <= 34 ? 1 : 2;
    rowCount += 1;
    rowsHeight += sigLines * 16;
  }

  // Row 4: .c4-node-counts.
  if (node.member_module_count > 0 || node.member_entity_count > 0) {
    rowCount += 1;
    rowsHeight += 16;
  }

  // Row 5: .c4-badge-row (wrapping against 252px inner row width).
  if (node.badges.length > 0) {
    const maxRowWidth = 252;
    const badgeGap = 4;
    let badgeRows = 1;
    let rowWidth = 0;
    for (const badge of node.badges) {
      const label = isExplorer
        ? friendlyBadgeLabel(badge)
        : (ARCHITECT_BADGE_LABELS[badge] ?? badge);
      const badgeWidth = Math.ceil(label.length * 6.2) + 16;
      if (rowWidth > 0 && rowWidth + badgeGap + badgeWidth > maxRowWidth) {
        badgeRows += 1;
        rowWidth = badgeWidth;
      } else {
        rowWidth = rowWidth === 0 ? badgeWidth : rowWidth + badgeGap + badgeWidth;
      }
    }
    rowCount += 1;
    rowsHeight += badgeRows * 22 + (badgeRows - 1) * 4;
  }

  // Row 6: .c4-node-actions (buttons + 2px top padding).
  rowCount += 1;
  rowsHeight += 32;

  const total = paddingV + borderV + rowsHeight + (rowCount - 1) * rowGap + fontBufferV;
  const floored = Math.max(nodeHeightForMode(mode), total);
  return Math.ceil(floored / 4) * 4;
}

type ElkGraph = ElkWorkerRequest['graph'];
type ElkInstance = {
  layout: (graph: ElkGraph) => Promise<{ children?: Array<{ id: string; x?: number; y?: number }> }>;
};

let elkWorker: Worker | null = null;
let elkWorkerNextId = 1;
const elkWorkerPending = new Map<
  number,
  {
    resolve: (positions: Array<[string, number, number]>) => void;
    reject: (err: Error) => void;
  }
>();
let inProcessElkPromise: Promise<ElkInstance> | null = null;

const layoutPositionCache = new Map<string, Array<[string, number, number]>>();
let layoutRunCount = 0;

export function clearLayoutPositionCache(): void {
  layoutPositionCache.clear();
}

export function getLayoutRunCount(): number {
  return layoutRunCount;
}

function shouldUseElkWorker(): boolean {
  if (typeof Worker === 'undefined' || Boolean(import.meta.env?.VITEST)) {
    return false;
  }
  if (typeof window !== 'undefined' && window.location?.protocol === 'file:') {
    return false;
  }
  if (isStaticPortalMode()) {
    return false;
  }
  return true;
}

function getOrCreateElkWorker(): Worker {
  if (elkWorker) {
    return elkWorker;
  }
  const worker = new Worker(new URL('./elkWorker.ts', import.meta.url), { type: 'module' });
  worker.onmessage = (event: MessageEvent<ElkWorkerResponse>) => {
    const msg = event.data;
    const pending = elkWorkerPending.get(msg.id);
    if (!pending) {
      return;
    }
    elkWorkerPending.delete(msg.id);
    if ('error' in msg) {
      pending.reject(new Error(msg.error));
    } else {
      pending.resolve(msg.positions);
    }
  };
  worker.onerror = (event: ErrorEvent) => {
    const err = new Error(event.message || 'ELK layout worker error');
    for (const pending of elkWorkerPending.values()) {
      pending.reject(err);
    }
    elkWorkerPending.clear();
    worker.terminate();
    if (elkWorker === worker) {
      elkWorker = null;
    }
  };
  elkWorker = worker;
  return worker;
}

async function getInProcessElk(): Promise<ElkInstance> {
  if (!inProcessElkPromise) {
    inProcessElkPromise = import('elkjs/lib/elk.bundled.js').then((mod) => {
      const ElkCtor = mod.default;
      return new ElkCtor() as ElkInstance;
    });
  }
  return inProcessElkPromise;
}

function buildLayoutCacheKey(
  direction: 'DOWN' | 'RIGHT',
  heightById: Map<string, number>,
  cappedNodes: HierarchyNode[],
  cappedEdges: HierarchyEdge[],
): string {
  return JSON.stringify([
    direction,
    cappedNodes.map((n) => [n.id, heightById.get(n.id) ?? 0]),
    cappedEdges.map((e) => [e.source, e.target]),
  ]);
}

function readCachedPositions(key: string): Map<string, { x: number; y: number }> | null {
  const hit = layoutPositionCache.get(key);
  if (!hit) {
    return null;
  }
  // Refresh LRU recency.
  layoutPositionCache.delete(key);
  layoutPositionCache.set(key, hit);
  const map = new Map<string, { x: number; y: number }>();
  for (const [id, x, y] of hit) {
    map.set(id, { x, y });
  }
  return map;
}

function writeCachedPositions(key: string, positions: Array<[string, number, number]>): void {
  if (layoutPositionCache.has(key)) {
    layoutPositionCache.delete(key);
  } else if (layoutPositionCache.size >= LAYOUT_CACHE_LIMIT) {
    const oldestKey = layoutPositionCache.keys().next().value;
    if (oldestKey !== undefined) {
      layoutPositionCache.delete(oldestKey);
    }
  }
  layoutPositionCache.set(key, positions);
}

async function runElkLayoutWithCache(
  cacheKey: string,
  elkGraph: ElkGraph,
): Promise<Map<string, { x: number; y: number }>> {
  const cached = readCachedPositions(cacheKey);
  if (cached) {
    return cached;
  }

  layoutRunCount += 1;
  let positions: Array<[string, number, number]>;
  const runInProcess = async (): Promise<Array<[string, number, number]>> => {
    const elk = await getInProcessElk();
    const laidOut = await elk.layout(elkGraph);
    return (laidOut.children ?? []).map((child) => [
      child.id,
      child.x ?? 0,
      child.y ?? 0,
    ]);
  };

  if (shouldUseElkWorker()) {
    try {
      const worker = getOrCreateElkWorker();
      const id = elkWorkerNextId++;
      positions = await new Promise<Array<[string, number, number]>>((resolve, reject) => {
        elkWorkerPending.set(id, { resolve, reject });
        const request: ElkWorkerRequest = { id, graph: elkGraph };
        worker.postMessage(request);
      });
    } catch {
      positions = await runInProcess();
    }
  } else {
    positions = await runInProcess();
  }

  writeCachedPositions(cacheKey, positions);
  const posById = new Map<string, { x: number; y: number }>();
  for (const [id, x, y] of positions) {
    posById.set(id, { x, y });
  }
  return posById;
}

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
  cappedEdges: HierarchyEdge[];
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

function enforceClientUnder150Cap<TEdge extends HierarchyEdge>(
  rawNodes: HierarchyNode[],
  rawEdges: TEdge[],
): {
  nodes: HierarchyNode[];
  edges: TEdge[];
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

  const dedupedEdgesMap = new Map<string, TEdge>();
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

function isNodeSparqlHighlighted(
  node: HierarchyNode,
  highlightedIris: Set<string>,
  level: C4Level,
): boolean {
  if (highlightedIris.has(node.id)) {
    return true;
  }
  if (
    level === 2 &&
    (node.kind === 'module' ||
      node.kind === 'planned_module' ||
      node.kind === 'external_package')
  ) {
    const entityPrefix = `${node.id}#`;
    for (const iri of highlightedIris) {
      if (iri.startsWith(entityPrefix)) {
        return true;
      }
    }
  }
  return false;
}

export function applySparqlHighlightsToNodes(
  nodes: Array<Node<C4NodeData, 'c4Node'>>,
  highlightedIris: Set<string>,
  level: C4Level,
): Array<Node<C4NodeData, 'c4Node'>> {
  let changed = false;
  const next = nodes.map((n) => {
    const highlighted = n.data.inFlowView
      ? false
      : isNodeSparqlHighlighted(n.data.node, highlightedIris, level);
    if (n.data.sparqlHighlighted === highlighted) {
      return n;
    }
    changed = true;
    return {
      ...n,
      data: {
        ...n.data,
        sparqlHighlighted: highlighted,
      },
    };
  });
  return changed ? next : nodes;
}

export function decorateC4Edges(
  cappedEdges: HierarchyEdge[],
  plan: ReconciliationPlanReport | null,
  mode: StudioMode,
): Array<Edge<C4EdgeData>> {
  const allPlanOps = plan ? [...plan.unsatisfied_operations, ...plan.satisfied_operations] : [];
  const forbidOps = allPlanOps.filter((op) => op.kind === 'forbid_relation');
  const requireRelOps = allPlanOps.filter((op) => op.kind === 'require_relation');

  return cappedEdges.map((edge) => {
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
}

export function decorateFlowEdges(
  cappedEdges: FlowEdge[],
  plan: ReconciliationPlanReport | null,
  mode: StudioMode,
): Array<Edge<C4EdgeData>> {
  const allPlanOps = plan ? [...plan.unsatisfied_operations, ...plan.satisfied_operations] : [];
  const forbidOps = allPlanOps.filter((op) => op.kind === 'forbid_relation');
  const requireRelOps = allPlanOps.filter((op) => op.kind === 'require_relation');

  return cappedEdges.map((edge) => {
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
      mode === 'explorer' ? edge.verb_label || friendlyEdgeVerb(edge.kind) : edge.kind;
    const labelParts: string[] = [baseLabel];
    if (isHeuristic) {
      labelParts.push(mode === 'explorer' ? 'suggested' : 'heuristic');
    }
    if (forbiddenByPlan) {
      labelParts.push(mode === 'explorer' ? 'remove' : 'FORBIDDEN');
    } else if (requiredByPlan) {
      labelParts.push(mode === 'explorer' ? 'planned' : 'REQUIRED');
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

  const heightById = new Map<string, number>();
  for (const n of cappedNodes) {
    heightById.set(n.id, estimateC4NodeHeight({ node: n, mode }));
  }

  const elkGraph: ElkGraph = {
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
      height: heightById.get(n.id) ?? nodeHeight,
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

  const cacheKey = buildLayoutCacheKey('DOWN', heightById, cappedNodes, cappedEdges);
  const posById = await runElkLayoutWithCache(cacheKey, elkGraph);

  const rfNodes: Array<Node<C4NodeData, 'c4Node'>> = cappedNodes.map((node, idx) => {
    const height = heightById.get(node.id) ?? nodeHeight;
    const pos = posById.get(node.id) ?? {
      x: (idx % 4) * (NODE_WIDTH + 56),
      y: Math.floor(idx / 4) * (height + 88),
    };
    const canDrillDown =
      (params.level === 1 &&
        (Boolean(node.has_child_concepts) || Boolean(node.drilldown_parent))) ||
      (params.level === 2 &&
        Boolean(node.drilldown_parent) &&
        (node.kind === 'module' ||
          node.kind === 'planned_module' ||
          node.kind === 'planned_entity'));

    const sparqlHighlighted = isNodeSparqlHighlighted(node, params.highlightedIris, params.level);

    return {
      id: node.id,
      type: 'c4Node',
      position: pos,
      width: NODE_WIDTH,
      height,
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
          y: height - 8,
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

  const rfEdges = decorateC4Edges(cappedEdges, params.plan, mode);

  return {
    nodes: rfNodes,
    edges: rfEdges,
    cappedEdges,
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

  const {
    nodes: cappedNodes,
    edges: cappedEdges,
    clientTruncated,
    clientHiddenNodes,
    clientHiddenEdges,
  } = enforceClientUnder150Cap(params.nodes, params.edges);

  const flowRoleMap = inferFlowRoleMap(params.nodes, cappedEdges, params.focalIri);

  const nodeHeight = nodeHeightForMode(params.mode);
  const heightById = new Map<string, number>();
  for (const n of cappedNodes) {
    heightById.set(
      n.id,
      estimateC4NodeHeight({
        node: n,
        mode: params.mode,
        flowRole: flowRoleMap.get(n.id) ?? 'downstream',
      }),
    );
  }

  const elkGraph: ElkGraph = {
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
      height: heightById.get(n.id) ?? nodeHeight,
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

  const cacheKey = buildLayoutCacheKey('RIGHT', heightById, cappedNodes, cappedEdges);
  const posById = await runElkLayoutWithCache(cacheKey, elkGraph);

  const rfNodes: Array<Node<C4NodeData, 'c4Node'>> = cappedNodes.map((node, idx) => {
    const height = heightById.get(node.id) ?? nodeHeight;
    const pos = posById.get(node.id) ?? {
      x: Math.floor(idx / 4) * (NODE_WIDTH + 104),
      y: (idx % 4) * (height + 56),
    };
    const flowRole = flowRoleMap.get(node.id) ?? 'downstream';
    const handleY = Math.round(height / 2 - 4);
    return {
      id: node.id,
      type: 'c4Node',
      position: pos,
      width: NODE_WIDTH,
      height,
      handles: [
        {
          type: 'target',
          position: Position.Left,
          x: 0,
          y: handleY,
          width: 8,
          height: 8,
        },
        {
          type: 'source',
          position: Position.Right,
          x: NODE_WIDTH - 8,
          y: handleY,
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

  const rfEdges = decorateFlowEdges(cappedEdges, params.plan, params.mode);

  return {
    nodes: rfNodes,
    edges: rfEdges,
    cappedEdges,
    truncated: params.serverTruncated || clientTruncated,
    hiddenNodeCount: params.serverHiddenNodes + clientHiddenNodes,
    hiddenEdgeCount: params.serverHiddenEdges + clientHiddenEdges,
  };
}
