import { friendlyEndpointLabel, sanitizeGrafrText } from './audience';
import { ApiError } from './api';
import type {
  ArchitecturalInvariantSummary,
  C4Level,
  EntitySourceResponse,
  ExecutiveOverviewResponse,
  FlowDirection,
  FlowEdge,
  FlowGraphResponse,
  FlowStepSummary,
  FriendlyViolation,
  GraphPath,
  GraphSearchResponse,
  HealthBadge,
  HierarchyEdge,
  HierarchyLens,
  HierarchyNode,
  HierarchyResponse,
  ImpactAnalysisResponse,
  ImpactCapabilitySummary,
  ImpactEntityRef,
  ImpactModuleSummary,
  NeighborhoodEntity,
  NeighborhoodResponse,
  PathFinderResponse,
  PathStep,
  PlanBriefResponse,
  PortalConcept,
  PortalContractLink,
  PortalEntity,
  PortalExternalSymbol,
  PortalModule,
  PortalStructuralRelation,
  ReconciliationPlanReport,
  SearchResultItem,
  SearchScope,
  ShapesListReport,
  StaticPortalSnapshot,
} from './types';

const MAX_VISIBLE_ITEMS = 149;
const MAX_NODES_WHEN_TRUNCATED = 70;
const MAX_FLOW_VISIBLE_NODES = 70;
const MAX_PATH_FINDER_RESULTS = 5;
const MAX_PATH_BFS_EXPANSIONS = 12_000;

let httpLoadedSnapshot: StaticPortalSnapshot | null = null;

export function getStaticSnapshot(): StaticPortalSnapshot | null {
  if (typeof window !== 'undefined' && window.__GRAFR_STATIC_SNAPSHOT__) {
    return window.__GRAFR_STATIC_SNAPSHOT__;
  }
  return httpLoadedSnapshot;
}

export function isStaticPortalMode(): boolean {
  return getStaticSnapshot() !== null;
}

export async function tryLoadStaticSnapshotFromHttp(): Promise<StaticPortalSnapshot | null> {
  if (typeof window === 'undefined') {
    return null;
  }
  if (window.__GRAFR_STATIC_SNAPSHOT__) {
    return window.__GRAFR_STATIC_SNAPSHOT__;
  }
  if (httpLoadedSnapshot) {
    return httpLoadedSnapshot;
  }
  if (window.location.protocol === 'file:') {
    return null;
  }
  try {
    const res = await fetch('./grafr-snapshot.json', { credentials: 'same-origin' });
    if (!res.ok) {
      return null;
    }
    const contentType = res.headers.get('content-type') ?? '';
    if (!contentType.includes('application/json') && !contentType.includes('text/json')) {
      return null;
    }
    const parsed = (await res.json()) as Partial<StaticPortalSnapshot>;
    if (!parsed || typeof parsed.schema_version !== 'string' || !parsed.executive_summary) {
      return null;
    }
    httpLoadedSnapshot = parsed as StaticPortalSnapshot;
    return httpLoadedSnapshot;
  } catch {
    return null;
  }
}

interface SnapshotIndex {
  snap: StaticPortalSnapshot;
  conceptByIri: Map<string, PortalConcept>;
  conceptChildren: Map<string, Set<string>>;
  conceptDescendants: Map<string, Set<string>>;
  moduleByIri: Map<string, PortalModule>;
  entityByIri: Map<string, PortalEntity>;
  moduleChildren: Map<string, Set<string>>;
  extSymByIri: Map<string, PortalExternalSymbol>;
  extPackages: Map<string, { ecosystem: string; package_name: string; symbolCount: number }>;
  outboundStruct: Map<string, PortalStructuralRelation[]>;
  inboundStruct: Map<string, PortalStructuralRelation[]>;
  outboundContract: Map<string, PortalContractLink[]>;
  inboundContract: Map<string, PortalContractLink[]>;
  verifiesByTarget: Map<string, Set<string>>;
  utilityModules: Set<string>;
  utilityEntities: Set<string>;
  entitiesByConcept: Map<string, Set<string>>;
}

const snapshotIndexCache = new WeakMap<StaticPortalSnapshot, SnapshotIndex>();

function isUtilityRepoPath(repoPath: string): boolean {
  const UTIL_TOKENS = new Set([
    'telemetry',
    'logging',
    'logger',
    'metrics',
    'tracing',
    'util',
    'utils',
    'helper',
    'helpers',
  ]);
  for (const seg of repoPath.split('/')) {
    const stem = (seg.split('.')[0] ?? seg).toLowerCase();
    if (UTIL_TOKENS.has(stem)) {
      return true;
    }
  }
  return false;
}

function getSnapshotIndex(snap: StaticPortalSnapshot): SnapshotIndex {
  const cached = snapshotIndexCache.get(snap);
  if (cached) {
    return cached;
  }

  const conceptByIri = new Map<string, PortalConcept>();
  const conceptChildren = new Map<string, Set<string>>();
  for (const c of snap.concepts) {
    conceptByIri.set(c.iri, c);
  }
  for (const c of snap.concepts) {
    for (const broader of c.broader_iris ?? []) {
      if (broader !== c.iri && conceptByIri.has(broader)) {
        let kids = conceptChildren.get(broader);
        if (!kids) {
          kids = new Set<string>();
          conceptChildren.set(broader, kids);
        }
        kids.add(c.iri);
      }
    }
  }

  const conceptDescendants = new Map<string, Set<string>>();
  for (const c of snap.concepts) {
    const visited = new Set<string>([c.iri]);
    const queue = [c.iri];
    while (queue.length > 0) {
      const curr = queue.shift()!;
      for (const kid of conceptChildren.get(curr) ?? []) {
        if (!visited.has(kid)) {
          visited.add(kid);
          queue.push(kid);
        }
      }
    }
    conceptDescendants.set(c.iri, visited);
  }

  const moduleByIri = new Map<string, PortalModule>();
  for (const m of snap.modules) {
    moduleByIri.set(m.iri, m);
  }

  const entityByIri = new Map<string, PortalEntity>();
  const moduleChildren = new Map<string, Set<string>>();
  const entitiesByConcept = new Map<string, Set<string>>();

  const addConceptBinding = (conceptIri: string, entityIri: string) => {
    let set = entitiesByConcept.get(conceptIri);
    if (!set) {
      set = new Set<string>();
      entitiesByConcept.set(conceptIri, set);
    }
    set.add(entityIri);
  };

  for (const m of snap.modules) {
    for (const cid of m.domain_concepts) {
      addConceptBinding(cid, m.iri);
    }
  }

  for (const e of snap.entities) {
    entityByIri.set(e.iri, e);
    const modIri = e.enclosing_module ?? (e.iri.includes('#') ? e.iri.split('#')[0] : undefined);
    if (modIri && moduleByIri.has(modIri)) {
      let kids = moduleChildren.get(modIri);
      if (!kids) {
        kids = new Set<string>();
        moduleChildren.set(modIri, kids);
      }
      kids.add(e.iri);
    }
    for (const cid of e.domain_concepts) {
      addConceptBinding(cid, e.iri);
    }
  }

  const extSymByIri = new Map<string, PortalExternalSymbol>();
  const extPackages = new Map<
    string,
    { ecosystem: string; package_name: string; symbolCount: number }
  >();
  for (const ext of snap.external_symbols) {
    extSymByIri.set(ext.iri, ext);
    const existing = extPackages.get(ext.package_iri);
    if (existing) {
      if (ext.qualified_name) {
        existing.symbolCount += 1;
      }
    } else {
      extPackages.set(ext.package_iri, {
        ecosystem: ext.ecosystem,
        package_name: ext.package_name,
        symbolCount: ext.qualified_name ? 1 : 0,
      });
    }
  }

  const outboundStruct = new Map<string, PortalStructuralRelation[]>();
  const inboundStruct = new Map<string, PortalStructuralRelation[]>();
  const verifiesByTarget = new Map<string, Set<string>>();
  for (const rel of snap.relations) {
    if (rel.kind.toLowerCase() === 'verifies') {
      let set = verifiesByTarget.get(rel.target);
      if (!set) {
        set = new Set<string>();
        verifiesByTarget.set(rel.target, set);
      }
      set.add(rel.source);
      continue;
    }
    let out = outboundStruct.get(rel.source);
    if (!out) {
      out = [];
      outboundStruct.set(rel.source, out);
    }
    out.push(rel);

    let inn = inboundStruct.get(rel.target);
    if (!inn) {
      inn = [];
      inboundStruct.set(rel.target, inn);
    }
    inn.push(rel);
  }

  const outboundContract = new Map<string, PortalContractLink[]>();
  const inboundContract = new Map<string, PortalContractLink[]>();
  for (const c of snap.contracts) {
    let out = outboundContract.get(c.source);
    if (!out) {
      out = [];
      outboundContract.set(c.source, out);
    }
    out.push(c);

    let inn = inboundContract.get(c.target);
    if (!inn) {
      inn = [];
      inboundContract.set(c.target, inn);
    }
    inn.push(c);
  }

  // Identify utility modules & entities deterministically
  const utilityModules = new Set<string>();
  const utilityEntities = new Set<string>();
  const modInbound = new Map<string, Set<string>>();
  const modOutbound = new Map<string, Set<string>>();
  for (const rel of snap.relations) {
    const srcMod = entityByIri.get(rel.source)?.enclosing_module;
    const dstMod = entityByIri.get(rel.target)?.enclosing_module;
    if (srcMod && dstMod && srcMod !== dstMod) {
      let inn = modInbound.get(dstMod);
      if (!inn) {
        inn = new Set();
        modInbound.set(dstMod, inn);
      }
      inn.add(srcMod);
      let out = modOutbound.get(srcMod);
      if (!out) {
        out = new Set();
        modOutbound.set(srcMod, out);
      }
      out.add(dstMod);
    }
  }

  for (const m of snap.modules) {
    if (m.badges.length > 0 || m.roles.length > 0 || m.domain_concepts.length > 0 || m.contract_keys.length > 0) {
      continue;
    }
    const fanIn = modInbound.get(m.iri)?.size ?? 0;
    const fanOut = modOutbound.get(m.iri)?.size ?? 0;
    if (isUtilityRepoPath(m.repo_path) || (fanIn >= 5 && fanOut === 0)) {
      utilityModules.add(m.iri);
      for (const kid of moduleChildren.get(m.iri) ?? []) {
        utilityEntities.add(kid);
      }
    }
  }

  for (const e of snap.entities) {
    if (utilityEntities.has(e.iri)) {
      continue;
    }
    if (
      e.domain_concepts.length > 0 ||
      e.roles.length > 0 ||
      e.entity_kind === 'Endpoint' ||
      e.entity_kind === 'DataStore' ||
      e.entity_kind === 'TypeDefinition' ||
      e.contract_keys.length > 0 ||
      e.badges.length > 0
    ) {
      continue;
    }
    const fanIn = (inboundStruct.get(e.iri) ?? []).length;
    const fanOut = (outboundStruct.get(e.iri) ?? []).length;
    if (isUtilityRepoPath(e.repo_path) || (fanIn >= 5 && fanOut === 0)) {
      utilityEntities.add(e.iri);
    }
  }

  const idx: SnapshotIndex = {
    snap,
    conceptByIri,
    conceptChildren,
    conceptDescendants,
    moduleByIri,
    entityByIri,
    moduleChildren,
    extSymByIri,
    extPackages,
    outboundStruct,
    inboundStruct,
    outboundContract,
    inboundContract,
    verifiesByTarget,
    utilityModules,
    utilityEntities,
    entitiesByConcept,
  };
  snapshotIndexCache.set(snap, idx);
  return idx;
}

function requireSnapshot(): StaticPortalSnapshot {
  const snap = getStaticSnapshot();
  if (!snap) {
    throw new ApiError(500, 'Static portal snapshot is not loaded');
  }
  return snap;
}

function topLevelGroupForPath(repoPath: string): string {
  const norm = repoPath.replace(/^\/+/, '');
  const idx = norm.indexOf('/');
  return idx > 0 ? norm.slice(0, idx) : 'root';
}

function kindSlugForEntityKind(entityKind: string): string {
  switch (entityKind) {
    case 'Endpoint':
      return 'endpoint';
    case 'TypeDefinition':
      return 'type_definition';
    case 'DataStore':
      return 'data_store';
    case 'Callable':
      return 'callable';
    case 'Module':
      return 'module';
    default:
      return 'code_entity';
  }
}

function orderedBadges(badges: Set<HealthBadge>): HealthBadge[] {
  const order: HealthBadge[] = [
    'curated',
    'inferred',
    'pending_change',
    'drifted',
    'gate_failed',
  ];
  return order.filter((b) => badges.has(b));
}

function buildModuleHierarchyNode(mod: PortalModule, inParentScope: boolean): HierarchyNode {
  return {
    id: mod.iri,
    kind: 'module',
    entity_kind: 'Module',
    label: mod.repo_path,
    display_name: mod.display_name,
    summary: mod.summary,
    summary_source: mod.summary_source,
    drilldown_parent: mod.iri,
    in_parent_scope: inParentScope,
    repo_path: mod.repo_path,
    language: mod.language,
    member_module_count: 1,
    member_entity_count: mod.member_entity_count,
    architectural_roles: mod.roles,
    domain_concepts: mod.domain_concepts,
    contract_keys: mod.contract_keys,
    linked_test_count: mod.linked_test_count,
    badges: mod.badges,
  };
}

function buildEntityHierarchyNode(ent: PortalEntity, inParentScope: boolean): HierarchyNode {
  return {
    id: ent.iri,
    kind: kindSlugForEntityKind(ent.entity_kind),
    entity_kind: ent.entity_kind,
    label: ent.qualified_name,
    display_name: ent.display_name,
    summary: ent.summary,
    summary_source: ent.summary_source,
    start_line: ent.start_line,
    end_line: ent.end_line,
    in_parent_scope: inParentScope,
    repo_path: ent.repo_path,
    language: ent.language,
    visibility: ent.visibility,
    signature: ent.signature,
    member_module_count: 0,
    member_entity_count: 0,
    architectural_roles: ent.roles,
    domain_concepts: ent.domain_concepts,
    contract_keys: ent.contract_keys,
    linked_test_count: ent.linked_test_count,
    badges: ent.badges,
  };
}

function buildExternalSymbolHierarchyNode(ext: PortalExternalSymbol): HierarchyNode {
  return {
    id: ext.iri,
    kind: 'external_symbol',
    entity_kind: 'ExternalSymbol',
    label: ext.display_name,
    display_name: ext.display_name,
    summary: `External ${ext.ecosystem} dependency from package ${ext.package_name}.`,
    summary_source: 'synthesized',
    in_parent_scope: false,
    language: ext.ecosystem,
    member_module_count: 0,
    member_entity_count: 0,
    badges: [],
  };
}

function enforceUnder150Cap(
  candidateNodes: HierarchyNode[],
  candidateEdges: HierarchyEdge[],
  pinnedIds: Set<string>,
): {
  nodes: HierarchyNode[];
  edges: HierarchyEdge[];
  truncated: boolean;
  hiddenNodeCount: number;
  hiddenEdgeCount: number;
} {
  const dedupNodesMap = new Map<string, HierarchyNode>();
  for (const n of candidateNodes) {
    if (!dedupNodesMap.has(n.id)) {
      dedupNodesMap.set(n.id, n);
    }
  }
  const nodes = Array.from(dedupNodesMap.values()).sort((a, b) => a.id.localeCompare(b.id));

  const dedupEdgesMap = new Map<string, HierarchyEdge>();
  for (const e of candidateEdges) {
    if (!dedupEdgesMap.has(e.id)) {
      dedupEdgesMap.set(e.id, e);
    }
  }
  const edges = Array.from(dedupEdgesMap.values()).sort((a, b) => a.id.localeCompare(b.id));

  if (nodes.length + edges.length <= MAX_VISIBLE_ITEMS) {
    return {
      nodes,
      edges,
      truncated: false,
      hiddenNodeCount: 0,
      hiddenEdgeCount: 0,
    };
  }

  const degree = new Map<string, number>();
  for (const e of edges) {
    degree.set(e.source, (degree.get(e.source) ?? 0) + Math.max(1, e.weight));
    degree.set(e.target, (degree.get(e.target) ?? 0) + Math.max(1, e.weight));
  }

  const nodeTier = (n: HierarchyNode): number => {
    let score = pinnedIds.has(n.id) || n.in_parent_scope ? 4 : 0;
    if (
      n.badges.some(
        (b) => b === 'gate_failed' || b === 'pending_change' || b === 'drifted',
      )
    ) {
      score += 8;
    }
    switch (n.kind) {
      case 'domain_concept':
      case 'endpoint':
      case 'data_store':
      case 'type_definition':
        score += 3;
        break;
      case 'module':
      case 'role_cluster':
      case 'contract_boundary':
        score += 2;
        break;
      default:
        score += 1;
        break;
    }
    return score;
  };

  const rankedNodes = [...nodes].sort((a, b) => {
    const td = nodeTier(b) - nodeTier(a);
    if (td !== 0) return td;
    const dd = (degree.get(b.id) ?? 0) - (degree.get(a.id) ?? 0);
    if (dd !== 0) return dd;
    if (b.member_entity_count !== a.member_entity_count) {
      return b.member_entity_count - a.member_entity_count;
    }
    return a.id.localeCompare(b.id);
  });

  const keptNodes = rankedNodes
    .slice(0, Math.min(MAX_NODES_WHEN_TRUNCATED, rankedNodes.length))
    .sort((a, b) => a.id.localeCompare(b.id));
  const keptIds = new Set(keptNodes.map((n) => n.id));

  const edgeTier = (e: HierarchyEdge): number => {
    if (e.kind === 'communicates_via') return 3;
    return e.confidence === 'resolved' ? 2 : 1;
  };
  const incidentEdges = edges
    .filter((e) => keptIds.has(e.source) && keptIds.has(e.target))
    .sort((a, b) => {
      const td = edgeTier(b) - edgeTier(a);
      if (td !== 0) return td;
      if (b.weight !== a.weight) return b.weight - a.weight;
      return a.id.localeCompare(b.id);
    });
  const keptEdges = incidentEdges
    .slice(0, Math.max(0, MAX_VISIBLE_ITEMS - keptNodes.length))
    .sort((a, b) => a.id.localeCompare(b.id));

  return {
    nodes: keptNodes,
    edges: keptEdges,
    truncated: true,
    hiddenNodeCount: Math.max(0, nodes.length - keptNodes.length),
    hiddenEdgeCount: Math.max(0, edges.length - keptEdges.length),
  };
}

function findRootConceptsCycleSafe(idx: SnapshotIndex): string[] {
  const roots: string[] = [];
  for (const c of idx.snap.concepts) {
    const hasValidBroader = (c.broader_iris ?? []).some(
      (b) => b !== c.iri && idx.conceptByIri.has(b),
    );
    if (!hasValidBroader) {
      roots.push(c.iri);
    }
  }
  const reachable = new Set<string>();
  for (const r of roots) {
    for (const d of idx.conceptDescendants.get(r) ?? []) {
      reachable.add(d);
    }
  }
  for (const c of idx.snap.concepts) {
    if (!reachable.has(c.iri)) {
      roots.push(c.iri);
      for (const d of idx.conceptDescendants.get(c.iri) ?? []) {
        reachable.add(d);
      }
    }
  }
  return Array.from(new Set(roots)).sort();
}

function entityClustersForLens(
  idx: SnapshotIndex,
  ent: PortalEntity,
  lens: HierarchyLens,
): string[] {
  if (lens === 'domain') {
    if (ent.domain_concepts.length > 0) {
      return ent.domain_concepts;
    }
    const mod = ent.enclosing_module ? idx.moduleByIri.get(ent.enclosing_module) : undefined;
    if (mod && mod.domain_concepts.length > 0) {
      return mod.domain_concepts;
    }
    return [`urn:grafr:cluster:unmapped:${topLevelGroupForPath(ent.repo_path)}`];
  }
  if (lens === 'role') {
    if (ent.roles.length > 0) {
      return ent.roles.map((r) => `urn:grafr:cluster:role:${r}`);
    }
    const bucket =
      ent.entity_kind === 'Endpoint'
        ? 'HttpHandler'
        : ent.entity_kind === 'DataStore'
          ? 'DataStore'
          : ent.entity_kind === 'TypeDefinition'
            ? 'DomainModel'
            : 'CoreLogic';
    return [`urn:grafr:cluster:role:${bucket}`];
  }
  if (ent.domain_concepts.length > 0) {
    return ent.domain_concepts;
  }
  return [`urn:grafr:cluster:boundary:${topLevelGroupForPath(ent.repo_path)}`];
}

function buildLevel1Slice(
  idx: SnapshotIndex,
  lens: HierarchyLens,
  parent: string | undefined,
  includeUtilities: boolean,
  includeHeuristic: boolean,
  autoUnwrapSingleRoot: boolean,
): {
  nodes: HierarchyNode[];
  edges: HierarchyEdge[];
  filteredUtilityCount: number;
  unwrappedRootId?: string;
  unwrappedRootLabel?: string;
} {
  interface ClusterAcc {
    kind: string;
    label: string;
    curationState?: string;
    hasChildConcepts: boolean;
    broaderConcepts: string[];
    modules: Set<string>;
    entities: Set<string>;
    roles: Set<string>;
    contractKeys: Set<string>;
    badges: Set<HealthBadge>;
  }

  const clusters = new Map<string, ClusterAcc>();
  const conceptToVisible = new Map<string, Set<string>>();
  let filteredUtilityCount = 0;
  let keepUnmapped = true;
  let unwrappedRootId: string | undefined;
  let unwrappedRootLabel: string | undefined;

  if (lens === 'domain') {
    let visibleConcepts: string[];
    if (parent) {
      keepUnmapped = false;
      const resolvedParent = idx.conceptByIri.has(parent)
        ? parent
        : idx.conceptByIri.has(`urn:grafr:concept:${parent}`)
          ? `urn:grafr:concept:${parent}`
          : undefined;
      if (resolvedParent) {
        const directKids = idx.conceptChildren.get(resolvedParent);
        visibleConcepts =
          directKids && directKids.size > 0
            ? Array.from(directKids).sort()
            : [resolvedParent];
      } else {
        visibleConcepts = [];
      }
    } else {
      const roots = findRootConceptsCycleSafe(idx);
      const firstRoot = roots[0];
      const rootKids = firstRoot ? idx.conceptChildren.get(firstRoot) : undefined;
      if (autoUnwrapSingleRoot && roots.length === 1 && firstRoot && rootKids && rootKids.size > 0) {
        unwrappedRootId = firstRoot;
        unwrappedRootLabel = idx.conceptByIri.get(firstRoot)?.pref_label ?? firstRoot;
        visibleConcepts = Array.from(rootKids).sort();
      } else {
        visibleConcepts = roots;
      }
    }

    for (const cIri of visibleConcepts) {
      const c = idx.conceptByIri.get(cIri);
      if (!c) continue;
      const kids = idx.conceptChildren.get(cIri);
      const acc: ClusterAcc = {
        kind: 'domain_concept',
        label: c.pref_label,
        curationState: c.curation_state,
        hasChildConcepts: Boolean(kids && kids.size > 0),
        broaderConcepts: c.broader_iris ?? [],
        modules: new Set(),
        entities: new Set(),
        roles: new Set(),
        contractKeys: new Set(),
        badges: new Set(c.badges),
      };
      for (const subIri of idx.conceptDescendants.get(cIri) ?? [cIri]) {
        const subC = idx.conceptByIri.get(subIri);
        if (subC) {
          for (const b of subC.badges) acc.badges.add(b);
        }
        let targets = conceptToVisible.get(subIri);
        if (!targets) {
          targets = new Set();
          conceptToVisible.set(subIri, targets);
        }
        targets.add(cIri);
      }
      clusters.set(cIri, acc);
    }
  }

  const contractParticipants = new Set<string>();
  for (const c of idx.snap.contracts) {
    contractParticipants.add(c.source);
    contractParticipants.add(c.target);
  }

  const entityToClusters = new Map<string, string[]>();
  for (const ent of idx.snap.entities) {
    if (
      !includeUtilities &&
      (idx.utilityEntities.has(ent.iri) ||
        (ent.enclosing_module && idx.utilityModules.has(ent.enclosing_module)))
    ) {
      filteredUtilityCount += 1;
      continue;
    }
    if (lens === 'contract' && ent.contract_keys.length === 0 && !contractParticipants.has(ent.iri)) {
      continue;
    }
    const rawAssigned = entityClustersForLens(idx, ent, lens);
    let assigned: string[];
    if (lens === 'domain') {
      const rolled = new Set<string>();
      for (const cid of rawAssigned) {
        if (idx.conceptByIri.has(cid)) {
          for (const vis of conceptToVisible.get(cid) ?? []) {
            rolled.add(vis);
          }
        } else if (keepUnmapped) {
          rolled.add(cid);
        }
      }
      assigned = Array.from(rolled);
    } else {
      assigned = rawAssigned;
    }
    if (assigned.length === 0) continue;

    entityToClusters.set(ent.iri, assigned);
    for (const cid of assigned) {
      let acc = clusters.get(cid);
      if (!acc) {
        const c = idx.conceptByIri.get(cid);
        let kind = 'cluster';
        let label = cid;
        if (c) {
          kind = 'domain_concept';
          label = c.pref_label;
        } else if (cid.startsWith('urn:grafr:cluster:unmapped:')) {
          kind = 'unmapped_cluster';
          label = `Unmapped (${cid.slice('urn:grafr:cluster:unmapped:'.length)})`;
        } else if (cid.startsWith('urn:grafr:cluster:role:')) {
          kind = 'role_cluster';
          label = cid.slice('urn:grafr:cluster:role:'.length);
        } else if (cid.startsWith('urn:grafr:cluster:boundary:')) {
          kind = 'contract_boundary';
          label = `Boundary (${cid.slice('urn:grafr:cluster:boundary:'.length)})`;
        }
        acc = {
          kind,
          label,
          curationState: c?.curation_state,
          hasChildConcepts: false,
          broaderConcepts: c?.broader_iris ?? [],
          modules: new Set(),
          entities: new Set(),
          roles: new Set(),
          contractKeys: new Set(),
          badges: new Set(c?.badges ?? []),
        };
        clusters.set(cid, acc);
      }
      acc.entities.add(ent.iri);
      if (ent.enclosing_module) {
        acc.modules.add(ent.enclosing_module);
        for (const b of idx.moduleByIri.get(ent.enclosing_module)?.badges ?? []) {
          if (b === 'gate_failed' || b === 'pending_change') acc.badges.add(b);
        }
      }
      for (const r of ent.roles) acc.roles.add(r);
      for (const k of ent.contract_keys) acc.contractKeys.add(k);
      for (const b of ent.badges) acc.badges.add(b);
    }
  }

  // Handle modules with zero child entities so they still appear in Level 1
  for (const mod of idx.snap.modules) {
    if ((idx.moduleChildren.get(mod.iri)?.size ?? 0) > 0) {
      continue;
    }
    if (!includeUtilities && idx.utilityModules.has(mod.iri)) {
      filteredUtilityCount += 1;
      continue;
    }
    if (lens === 'contract' && mod.contract_keys.length === 0 && !contractParticipants.has(mod.iri)) {
      continue;
    }
    const rawAssigned =
      lens === 'domain'
        ? mod.domain_concepts.length > 0
          ? mod.domain_concepts
          : [`urn:grafr:cluster:unmapped:${topLevelGroupForPath(mod.repo_path)}`]
        : lens === 'role'
          ? (mod.roles.length > 0
              ? mod.roles.map((r) => `urn:grafr:cluster:role:${r}`)
              : ['urn:grafr:cluster:role:CoreLogic'])
          : mod.domain_concepts.length > 0
            ? mod.domain_concepts
            : [`urn:grafr:cluster:boundary:${topLevelGroupForPath(mod.repo_path)}`];

    let assigned: string[];
    if (lens === 'domain') {
      const rolled = new Set<string>();
      for (const cid of rawAssigned) {
        if (idx.conceptByIri.has(cid)) {
          for (const vis of conceptToVisible.get(cid) ?? []) rolled.add(vis);
        } else if (keepUnmapped) {
          rolled.add(cid);
        }
      }
      assigned = Array.from(rolled);
    } else {
      assigned = rawAssigned;
    }
    if (assigned.length === 0) continue;
    entityToClusters.set(mod.iri, assigned);
    for (const cid of assigned) {
      let acc = clusters.get(cid);
      if (!acc) {
        const c = idx.conceptByIri.get(cid);
        acc = {
          kind: c
            ? 'domain_concept'
            : cid.startsWith('urn:grafr:cluster:unmapped:')
              ? 'unmapped_cluster'
              : cid.startsWith('urn:grafr:cluster:role:')
                ? 'role_cluster'
                : 'contract_boundary',
          label:
            c?.pref_label ??
            (cid.startsWith('urn:grafr:cluster:unmapped:')
              ? `Unmapped (${cid.slice('urn:grafr:cluster:unmapped:'.length)})`
              : cid.startsWith('urn:grafr:cluster:role:')
                ? cid.slice('urn:grafr:cluster:role:'.length)
                : `Boundary (${cid.slice('urn:grafr:cluster:boundary:'.length)})`),
          curationState: c?.curation_state,
          hasChildConcepts: false,
          broaderConcepts: c?.broader_iris ?? [],
          modules: new Set(),
          entities: new Set(),
          roles: new Set(),
          contractKeys: new Set(),
          badges: new Set(c?.badges ?? []),
        };
        clusters.set(cid, acc);
      }
      acc.modules.add(mod.iri);
      for (const b of mod.badges) acc.badges.add(b);
    }
  }

  const structAgg = new Map<string, { src: string; dst: string; weight: number; anyResolved: boolean }>();
  if (lens !== 'contract') {
    for (const rel of idx.snap.relations) {
      if (rel.confidence === 'heuristic' && !includeHeuristic) continue;
      if (rel.kind.toLowerCase() === 'verifies') continue;
      const scList = entityToClusters.get(rel.source);
      const dcList = entityToClusters.get(rel.target);
      if (!scList || !dcList) continue;
      const isRes = rel.confidence !== 'heuristic';
      for (const sc of scList) {
        for (const dc of dcList) {
          if (sc === dc) continue;
          const k = `${sc}\0${dc}`;
          const cur = structAgg.get(k);
          if (cur) {
            cur.weight += 1;
            cur.anyResolved = cur.anyResolved || isRes;
          } else {
            structAgg.set(k, { src: sc, dst: dc, weight: 1, anyResolved: isRes });
          }
        }
      }
    }
  }

  const contractAgg = new Map<string, { src: string; dst: string; weight: number; keys: Set<string> }>();
  for (const ce of idx.snap.contracts) {
    const scList = entityToClusters.get(ce.source);
    const dcList = entityToClusters.get(ce.target);
    if (!scList || !dcList) continue;
    for (const sc of scList) {
      for (const dc of dcList) {
        if (sc === dc) continue;
        const k = `${sc}\0${dc}`;
        const cur = contractAgg.get(k);
        if (cur) {
          cur.weight += 1;
          for (const ck of ce.contract_keys) cur.keys.add(ck);
        } else {
          contractAgg.set(k, {
            src: sc,
            dst: dc,
            weight: 1,
            keys: new Set(ce.contract_keys),
          });
        }
      }
    }
  }

  const nodes: HierarchyNode[] = [];
  for (const [cid, acc] of clusters.entries()) {
    const modCount = acc.modules.size;
    const entCount = acc.entities.size;
    const conceptRec = idx.conceptByIri.get(cid);
    const summary =
      acc.kind === 'domain_concept'
        ? conceptRec?.summary ??
          conceptRec?.definition ??
          `Business capability spanning ${modCount} ${modCount === 1 ? 'component' : 'components'} and ${entCount} ${entCount === 1 ? 'function/endpoint' : 'functions/endpoints'}.`
        : acc.kind === 'unmapped_cluster'
          ? `Code area spanning ${modCount} ${modCount === 1 ? 'component' : 'components'} and ${entCount} uncategorized ${entCount === 1 ? 'item' : 'items'}.`
          : acc.kind === 'role_cluster'
            ? `Architectural layer containing ${modCount} ${modCount === 1 ? 'component' : 'components'} and ${entCount} ${entCount === 1 ? 'item' : 'items'}.`
            : `Integration boundary spanning ${modCount} ${modCount === 1 ? 'component' : 'components'} and ${entCount} ${entCount === 1 ? 'item' : 'items'}.`;

    const summarySource =
      acc.kind === 'domain_concept'
        ? conceptRec?.summary_source ?? (conceptRec?.definition ? 'curated' : 'synthesized')
        : 'synthesized';

    nodes.push({
      id: cid,
      kind: acc.kind,
      label: acc.label,
      display_name: acc.label,
      summary,
      summary_source: summarySource,
      has_child_concepts: acc.hasChildConcepts,
      broader_concepts: acc.broaderConcepts,
      drilldown_parent: cid,
      in_parent_scope: true,
      curation_state: acc.curationState,
      member_module_count: modCount,
      member_entity_count: entCount,
      architectural_roles: Array.from(acc.roles).sort(),
      contract_keys: Array.from(acc.contractKeys).sort(),
      linked_test_count: conceptRec?.linked_test_count ?? 0,
      badges: orderedBadges(acc.badges),
    });
  }

  const edges: HierarchyEdge[] = [];
  for (const { src, dst, weight, anyResolved } of structAgg.values()) {
    edges.push({
      id: `edge:depends_on:${src}->${dst}`,
      source: src,
      target: dst,
      kind: 'depends_on',
      confidence: anyResolved ? 'resolved' : 'heuristic',
      weight,
    });
  }
  for (const { src, dst, weight, keys } of contractAgg.values()) {
    edges.push({
      id: `edge:communicates_via:${src}->${dst}`,
      source: src,
      target: dst,
      kind: 'communicates_via',
      confidence: 'resolved',
      weight,
      contract_keys: Array.from(keys).sort(),
    });
  }

  return {
    nodes,
    edges,
    filteredUtilityCount,
    unwrappedRootId,
    unwrappedRootLabel,
  };
}

function moduleMatchesParentCluster(
  idx: SnapshotIndex,
  mod: PortalModule,
  parent: string,
  includeUtilities: boolean,
): boolean {
  if (mod.iri === parent) return true;
  const kids = Array.from(idx.moduleChildren.get(mod.iri) ?? []);

  if (parent.startsWith('urn:grafr:concept:')) {
    const desc = idx.conceptDescendants.get(parent);
    if (!desc) return false;
    if (mod.domain_concepts.some((c) => desc.has(c))) return true;
    return kids.some((k) =>
      (idx.entityByIri.get(k)?.domain_concepts ?? []).some((c) => desc.has(c)),
    );
  }

  if (
    parent.startsWith('urn:grafr:cluster:unmapped:') ||
    parent.startsWith('urn:grafr:cluster:boundary:')
  ) {
    const dir = parent.startsWith('urn:grafr:cluster:unmapped:')
      ? parent.slice('urn:grafr:cluster:unmapped:'.length)
      : parent.slice('urn:grafr:cluster:boundary:'.length);
    if (topLevelGroupForPath(mod.repo_path) !== dir) return false;
    if (!parent.startsWith('urn:grafr:cluster:unmapped:')) return true;
    if (mod.domain_concepts.length > 0) return false;
    if (kids.length === 0) return true;
    return kids.some(
      (k) =>
        (includeUtilities || !idx.utilityEntities.has(k)) &&
        (idx.entityByIri.get(k)?.domain_concepts.length ?? 0) === 0,
    );
  }

  if (parent.startsWith('urn:grafr:cluster:role:')) {
    const role = parent.slice('urn:grafr:cluster:role:'.length);
    if (mod.roles.includes(role)) return true;
    return kids.some((k) => {
      const ent = idx.entityByIri.get(k);
      if (!ent) return false;
      return entityClustersForLens(idx, ent, 'role').some((cid) => cid.endsWith(`:${role}`));
    });
  }

  const slugConcept = `urn:grafr:concept:${parent}`;
  if (idx.conceptByIri.has(slugConcept)) {
    return moduleMatchesParentCluster(idx, mod, slugConcept, includeUtilities);
  }
  const norm = parent.replace(/^\/+/, '').replace(/\/+$/, '');
  return mod.repo_path === norm || mod.repo_path.startsWith(`${norm}/`);
}

function buildLevel2Slice(
  idx: SnapshotIndex,
  lens: HierarchyLens,
  parent: string | undefined,
  includeUtilities: boolean,
  includeHeuristic: boolean,
  includeNeighbors: boolean,
): {
  nodes: HierarchyNode[];
  edges: HierarchyEdge[];
  filteredUtilityCount: number;
  pinnedIds: Set<string>;
} {
  let filteredUtilityCount = 0;
  const allowedModules = new Set<string>();
  for (const mod of idx.snap.modules) {
    if (!includeUtilities && idx.utilityModules.has(mod.iri) && parent !== mod.iri) {
      filteredUtilityCount += 1;
      continue;
    }
    allowedModules.add(mod.iri);
  }

  const resolveL2Endpoint = (iri: string): string | undefined => {
    const ent = idx.entityByIri.get(iri);
    if (ent) return ent.enclosing_module;
    if (idx.moduleByIri.has(iri)) return iri;
    const ext = idx.extSymByIri.get(iri);
    if (ext) return ext.package_iri;
    if (idx.extPackages.has(iri)) return iri;
    return undefined;
  };

  const structAgg = new Map<string, { src: string; dst: string; weight: number; anyResolved: boolean }>();
  for (const rel of idx.snap.relations) {
    if (rel.confidence === 'heuristic' && !includeHeuristic) continue;
    if (rel.kind.toLowerCase() === 'verifies') continue;
    const src = resolveL2Endpoint(rel.source);
    const dst = resolveL2Endpoint(rel.target);
    if (!src || !dst || src === dst) continue;
    if (
      (idx.moduleByIri.has(src) && !allowedModules.has(src)) ||
      (idx.moduleByIri.has(dst) && !allowedModules.has(dst))
    ) {
      continue;
    }
    const isRes = rel.confidence !== 'heuristic';
    const key = `${src}\0${dst}`;
    const cur = structAgg.get(key);
    if (cur) {
      cur.weight += 1;
      cur.anyResolved = cur.anyResolved || isRes;
    } else {
      structAgg.set(key, { src, dst, weight: 1, anyResolved: isRes });
    }
  }

  const contractAgg = new Map<string, { src: string; dst: string; weight: number; keys: Set<string> }>();
  for (const ce of idx.snap.contracts) {
    const src = resolveL2Endpoint(ce.source);
    const dst = resolveL2Endpoint(ce.target);
    if (!src || !dst || src === dst) continue;
    if (
      (idx.moduleByIri.has(src) && !allowedModules.has(src)) ||
      (idx.moduleByIri.has(dst) && !allowedModules.has(dst))
    ) {
      continue;
    }
    const key = `${src}\0${dst}`;
    const cur = contractAgg.get(key);
    if (cur) {
      cur.weight += 1;
      for (const ck of ce.contract_keys) cur.keys.add(ck);
    } else {
      contractAgg.set(key, { src, dst, weight: 1, keys: new Set(ce.contract_keys) });
    }
  }

  const primaryScope = new Set<string>();
  for (const modIri of allowedModules) {
    const mod = idx.moduleByIri.get(modIri);
    if (!mod) continue;
    if (!parent || moduleMatchesParentCluster(idx, mod, parent, includeUtilities)) {
      primaryScope.add(modIri);
    }
  }

  if (lens === 'contract') {
    const contractMods = new Set<string>();
    for (const c of contractAgg.values()) {
      contractMods.add(c.src);
      contractMods.add(c.dst);
    }
    for (const mIri of Array.from(primaryScope)) {
      const hasKeys = (idx.moduleByIri.get(mIri)?.contract_keys.length ?? 0) > 0;
      if (!contractMods.has(mIri) && !hasKeys) {
        primaryScope.delete(mIri);
      }
    }
  }

  const visibleIds = new Set<string>(primaryScope);
  if (parent) {
    if (includeNeighbors) {
      for (const e of [...structAgg.values(), ...contractAgg.values()]) {
        if (primaryScope.has(e.src)) visibleIds.add(e.dst);
        else if (primaryScope.has(e.dst)) visibleIds.add(e.src);
      }
    }
  } else if (lens !== 'contract' && includeNeighbors) {
    for (const pkgIri of idx.extPackages.keys()) {
      visibleIds.add(pkgIri);
    }
  }

  const nodes: HierarchyNode[] = [];
  for (const id of visibleIds) {
    const mod = idx.moduleByIri.get(id);
    if (mod) {
      nodes.push(buildModuleHierarchyNode(mod, primaryScope.has(id)));
      continue;
    }
    const pkg = idx.extPackages.get(id);
    if (pkg) {
      const label = `${pkg.ecosystem}:${pkg.package_name}`;
      nodes.push({
        id,
        kind: 'external_package',
        entity_kind: 'ExternalSymbol',
        label,
        display_name: label,
        summary: `External ${pkg.ecosystem} package ${pkg.package_name} (${pkg.symbolCount} ${pkg.symbolCount === 1 ? 'referenced symbol' : 'referenced symbols'}).`,
        summary_source: 'synthesized',
        in_parent_scope: false,
        language: pkg.ecosystem,
        member_module_count: 0,
        member_entity_count: pkg.symbolCount,
        badges: [],
      });
    }
  }

  const edges: HierarchyEdge[] = [];
  if (lens !== 'contract') {
    for (const { src, dst, weight, anyResolved } of structAgg.values()) {
      if (visibleIds.has(src) && visibleIds.has(dst)) {
        edges.push({
          id: `edge:depends_on:${src}->${dst}`,
          source: src,
          target: dst,
          kind: 'depends_on',
          confidence: anyResolved ? 'resolved' : 'heuristic',
          weight,
        });
      }
    }
  }
  for (const { src, dst, weight, keys } of contractAgg.values()) {
    if (visibleIds.has(src) && visibleIds.has(dst)) {
      edges.push({
        id: `edge:communicates_via:${src}->${dst}`,
        source: src,
        target: dst,
        kind: 'communicates_via',
        confidence: 'resolved',
        weight,
        contract_keys: Array.from(keys).sort(),
      });
    }
  }

  return { nodes, edges, filteredUtilityCount, pinnedIds: primaryScope };
}

function buildLevel3Slice(
  idx: SnapshotIndex,
  lens: HierarchyLens,
  parent: string | undefined,
  focus: string | undefined,
  includeUtilities: boolean,
  includeHeuristic: boolean,
): {
  nodes: HierarchyNode[];
  edges: HierarchyEdge[];
  filteredUtilityCount: number;
  pinnedIds: Set<string>;
} {
  let filteredUtilityCount = 0;
  let resolvedMod: string | undefined;
  if (parent) {
    if (idx.moduleByIri.has(parent)) resolvedMod = parent;
    else if (idx.moduleByIri.has(`urn:grafr:entity:${parent}`)) {
      resolvedMod = `urn:grafr:entity:${parent}`;
    } else if (parent.includes('#')) {
      const m = parent.split('#')[0];
      if (m && idx.moduleByIri.has(m)) resolvedMod = m;
    }
  }

  let resolvedFocus: string | undefined;
  if (focus) {
    if (idx.entityByIri.has(focus) || idx.extSymByIri.has(focus)) {
      resolvedFocus = focus;
    } else if (focus.includes('#') && idx.entityByIri.has(`urn:grafr:entity:${focus}`)) {
      resolvedFocus = `urn:grafr:entity:${focus}`;
    }
  }

  const seeds = new Set<string>();
  const pinned = new Set<string>();
  if (resolvedFocus) {
    seeds.add(resolvedFocus);
    pinned.add(resolvedFocus);
  }
  if (resolvedMod) {
    for (const kid of idx.moduleChildren.get(resolvedMod) ?? []) {
      if (!includeUtilities && idx.utilityEntities.has(kid)) {
        filteredUtilityCount += 1;
        continue;
      }
      seeds.add(kid);
    }
  } else if (seeds.size === 0) {
    for (const ent of idx.snap.entities) {
      if (!includeUtilities && idx.utilityEntities.has(ent.iri)) {
        filteredUtilityCount += 1;
        continue;
      }
      if (lens === 'contract' && ent.contract_keys.length === 0) continue;
      seeds.add(ent.iri);
    }
  }

  const canTraverseStruct = (rel: PortalStructuralRelation): boolean => {
    if (rel.confidence === 'heuristic' && !includeHeuristic) return false;
    if (idx.moduleByIri.has(rel.source) || idx.moduleByIri.has(rel.target)) return false;
    if (!includeUtilities && (idx.utilityEntities.has(rel.source) || idx.utilityEntities.has(rel.target))) {
      return false;
    }
    return true;
  };

  const maxHops = resolvedFocus ? 2 : resolvedMod ? 1 : 0;
  const visited = new Set<string>(seeds);
  if (maxHops > 0) {
    const queue: Array<[string, number]> = Array.from(seeds).map((s) => [s, 0]);
    while (queue.length > 0) {
      const [curr, depth] = queue.shift()!;
      if (depth >= maxHops) continue;
      for (const rel of idx.outboundStruct.get(curr) ?? []) {
        if (canTraverseStruct(rel) && !visited.has(rel.target)) {
          visited.add(rel.target);
          queue.push([rel.target, depth + 1]);
        }
      }
      for (const rel of idx.inboundStruct.get(curr) ?? []) {
        if (canTraverseStruct(rel) && !visited.has(rel.source)) {
          visited.add(rel.source);
          queue.push([rel.source, depth + 1]);
        }
      }
      for (const ce of idx.outboundContract.get(curr) ?? []) {
        if (!visited.has(ce.target)) {
          visited.add(ce.target);
          queue.push([ce.target, depth + 1]);
        }
      }
      for (const ce of idx.inboundContract.get(curr) ?? []) {
        if (!visited.has(ce.source)) {
          visited.add(ce.source);
          queue.push([ce.source, depth + 1]);
        }
      }
    }
  }

  const nodes: HierarchyNode[] = [];
  for (const id of visited) {
    const ent = idx.entityByIri.get(id);
    if (ent) {
      nodes.push(buildEntityHierarchyNode(ent, seeds.has(id)));
      continue;
    }
    const ext = idx.extSymByIri.get(id);
    if (ext) {
      nodes.push(buildExternalSymbolHierarchyNode(ext));
    }
  }

  const visibleIds = new Set(nodes.map((n) => n.id));
  const edges: HierarchyEdge[] = [];
  if (lens !== 'contract') {
    for (const src of visibleIds) {
      for (const rel of idx.outboundStruct.get(src) ?? []) {
        if (rel.confidence === 'heuristic' && !includeHeuristic) continue;
        if (!visibleIds.has(rel.target)) continue;
        const normKind = rel.kind === 'calls' ? 'calls' : 'depends_on';
        edges.push({
          id: `edge:${normKind}:${rel.confidence}:${rel.source}->${rel.target}`,
          source: rel.source,
          target: rel.target,
          kind: normKind,
          confidence: rel.confidence,
          weight: 1,
        });
      }
    }
  }
  for (const src of visibleIds) {
    for (const ce of idx.outboundContract.get(src) ?? []) {
      if (!visibleIds.has(ce.target)) continue;
      edges.push({
        id: `edge:communicates_via:${ce.source}->${ce.target}`,
        source: ce.source,
        target: ce.target,
        kind: 'communicates_via',
        confidence: 'resolved',
        weight: 1,
        contract_keys: ce.contract_keys,
      });
    }
  }

  return {
    nodes,
    edges,
    filteredUtilityCount,
    pinnedIds: pinned.size > 0 ? pinned : seeds,
  };
}

interface ResolvedTarget {
  focalIri: string;
  focalLabel: string;
  focalKind: string;
  seedEntities: Set<string>;
  allowModules: boolean;
}

function resolveTarget(idx: SnapshotIndex, raw: string): ResolvedTarget {
  const conceptCand = idx.conceptByIri.has(raw)
    ? raw
    : !raw.includes('/') && !raw.includes('#') && !raw.startsWith('urn:') && idx.conceptByIri.has(`urn:grafr:concept:${raw}`)
      ? `urn:grafr:concept:${raw}`
      : undefined;

  if (conceptCand) {
    const c = idx.conceptByIri.get(conceptCand)!;
    const seeds = new Set<string>();
    for (const subC of idx.conceptDescendants.get(conceptCand) ?? [conceptCand]) {
      for (const entIri of idx.entitiesByConcept.get(subC) ?? []) {
        if (idx.entityByIri.has(entIri)) {
          seeds.add(entIri);
        } else if (idx.moduleByIri.has(entIri)) {
          seeds.add(entIri);
          for (const kid of idx.moduleChildren.get(entIri) ?? []) {
            seeds.add(kid);
          }
        }
      }
    }
    return {
      focalIri: conceptCand,
      focalLabel: c.pref_label,
      focalKind: 'domain_concept',
      seedEntities: seeds,
      allowModules: true,
    };
  }

  let modIri: string | undefined;
  if (idx.moduleByIri.has(raw)) modIri = raw;
  else if (idx.moduleByIri.has(`urn:grafr:entity:${raw}`)) modIri = `urn:grafr:entity:${raw}`;

  if (modIri) {
    const mod = idx.moduleByIri.get(modIri)!;
    const kids = Array.from(idx.moduleChildren.get(modIri) ?? []);
    const seeds = new Set<string>(kids.length > 0 ? kids : [modIri]);
    seeds.add(modIri);
    return {
      focalIri: modIri,
      focalLabel: mod.display_name,
      focalKind: 'module',
      seedEntities: seeds,
      allowModules: true,
    };
  }

  let entIri: string | undefined;
  if (idx.entityByIri.has(raw)) entIri = raw;
  else if (raw.includes('#') && idx.entityByIri.has(`urn:grafr:entity:${raw}`)) {
    entIri = `urn:grafr:entity:${raw}`;
  }
  if (entIri) {
    const ent = idx.entityByIri.get(entIri)!;
    return {
      focalIri: entIri,
      focalLabel: ent.display_name,
      focalKind: kindSlugForEntityKind(ent.entity_kind),
      seedEntities: new Set([entIri]),
      allowModules: false,
    };
  }

  if (idx.extSymByIri.has(raw)) {
    const ext = idx.extSymByIri.get(raw)!;
    return {
      focalIri: raw,
      focalLabel: ext.display_name,
      focalKind: 'external_symbol',
      seedEntities: new Set([raw]),
      allowModules: false,
    };
  }

  if (idx.extPackages.has(raw)) {
    const pkg = idx.extPackages.get(raw)!;
    const seeds = new Set<string>([raw]);
    for (const ext of idx.snap.external_symbols) {
      if (ext.package_iri === raw) seeds.add(ext.iri);
    }
    return {
      focalIri: raw,
      focalLabel: `${pkg.ecosystem}:${pkg.package_name}`,
      focalKind: 'external_package',
      seedEntities: seeds,
      allowModules: true,
    };
  }

  throw new ApiError(
    404,
    `Target '${raw}' did not match any DomainConcept, Module, CodeEntity, or ExternalSymbol`,
  );
}

function edgeVerbLabel(
  idx: SnapshotIndex,
  kind: string,
  targetIri: string,
  contractKeys: string[],
): string {
  if (kind === 'calls') return 'calls';
  if (kind === 'communicates_via') {
    if (contractKeys.length > 0) {
      return `connects via ${contractKeys.join(', ')}`;
    }
    const targetEnt = idx.entityByIri.get(targetIri);
    if (targetEnt?.entity_kind === 'DataStore') {
      return `reads/writes ${targetEnt.qualified_name}`;
    }
    return 'connects via API/DB';
  }
  const targetEnt = idx.entityByIri.get(targetIri);
  if (targetEnt?.entity_kind === 'DataStore') {
    return `reads/writes ${targetEnt.qualified_name}`;
  }
  return 'uses';
}

function displayLabelForIri(idx: SnapshotIndex, iri: string): string {
  const c = idx.conceptByIri.get(iri);
  if (c) return c.pref_label;
  const m = idx.moduleByIri.get(iri);
  if (m) return m.display_name;
  const e = idx.entityByIri.get(iri);
  if (e) return e.display_name;
  const ext = idx.extSymByIri.get(iri);
  if (ext) return ext.display_name;
  const pkg = idx.extPackages.get(iri);
  if (pkg) return `${pkg.ecosystem}:${pkg.package_name}`;
  return friendlyEndpointLabel(iri);
}

function formatPathStepExplanation(
  srcLabel: string,
  dstLabel: string,
  predicate: string,
  contractKeys: string[],
): string {
  switch (predicate) {
    case 'calls':
      return `${srcLabel} calls ${dstLabel}`;
    case 'callsEndpoint':
      return `${srcLabel} calls API endpoint ${dstLabel}`;
    case 'readsFrom':
      return `${srcLabel} reads from ${dstLabel}`;
    case 'writesTo':
      return `${srcLabel} writes to ${dstLabel}`;
    case 'publishesTo':
      return `${srcLabel} publishes events to ${dstLabel}`;
    case 'subscribesTo':
      return `${srcLabel} subscribes to ${dstLabel}`;
    case 'communicatesVia':
      return contractKeys.length > 0
        ? `${srcLabel} connects to ${dstLabel} via ${contractKeys.join(', ')}`
        : `${srcLabel} connects to ${dstLabel}`;
    case 'implements':
      return `${srcLabel} implements ${dstLabel}`;
    case 'implemented_by':
      return `${srcLabel} is implemented by ${dstLabel}`;
    case 'extends':
    case 'inherits':
      return `${srcLabel} extends ${dstLabel}`;
    case 'extended_by':
      return `${srcLabel} is extended by ${dstLabel}`;
    case 'imports':
      return `${srcLabel} imports ${dstLabel}`;
    case 'contains':
      return `${srcLabel} contains ${dstLabel}`;
    default:
      return `${srcLabel} uses ${dstLabel}`;
  }
}

export const staticApi = {
  async getHierarchy(params: {
    level: C4Level;
    lens: HierarchyLens;
    parent?: string;
    focus?: string;
    include_heuristic: boolean;
    include_utilities: boolean;
    include_tests?: boolean;
    include_neighbors?: boolean;
    auto_unwrap_single_root?: boolean;
  }): Promise<HierarchyResponse> {
    const snap = requireSnapshot();
    const idx = getSnapshotIndex(snap);
    const parentNorm = params.parent?.trim() || undefined;
    const focusNorm = params.focus?.trim() || undefined;
    const includeNeighbors = params.include_neighbors !== false;

    let nodes: HierarchyNode[];
    let edges: HierarchyEdge[];
    let filteredUtilityCount = 0;
    let pinnedIds = new Set<string>();
    let unwrappedRootId: string | undefined;
    let unwrappedRootLabel: string | undefined;

    if (params.level === 1) {
      const res = buildLevel1Slice(
        idx,
        params.lens,
        parentNorm,
        params.include_utilities,
        params.include_heuristic,
        Boolean(params.auto_unwrap_single_root),
      );
      nodes = res.nodes;
      edges = res.edges;
      filteredUtilityCount = res.filteredUtilityCount;
      unwrappedRootId = res.unwrappedRootId;
      unwrappedRootLabel = res.unwrappedRootLabel;
    } else if (params.level === 2) {
      const res = buildLevel2Slice(
        idx,
        params.lens,
        parentNorm,
        params.include_utilities,
        params.include_heuristic,
        includeNeighbors,
      );
      nodes = res.nodes;
      edges = res.edges;
      filteredUtilityCount = res.filteredUtilityCount;
      pinnedIds = res.pinnedIds;
    } else {
      const res = buildLevel3Slice(
        idx,
        params.lens,
        parentNorm,
        focusNorm,
        params.include_utilities,
        params.include_heuristic,
      );
      nodes = res.nodes;
      edges = res.edges;
      filteredUtilityCount = res.filteredUtilityCount;
      pinnedIds = res.pinnedIds;
    }

    const capped = enforceUnder150Cap(nodes, edges, pinnedIds);
    return {
      level: params.level,
      lens: params.lens,
      parent: parentNorm,
      focus: focusNorm,
      include_heuristic: params.include_heuristic,
      include_utilities: params.include_utilities,
      include_tests: Boolean(params.include_tests),
      total_visible_items: capped.nodes.length + capped.edges.length,
      truncated: capped.truncated,
      hidden_node_count: capped.hiddenNodeCount,
      hidden_edge_count: capped.hiddenEdgeCount,
      filtered_utility_count: filteredUtilityCount,
      filtered_test_count: 0,
      behavioral_failed: false,
      unwrapped_root_id: unwrappedRootId,
      unwrapped_root_label: unwrappedRootLabel,
      nodes: capped.nodes,
      edges: capped.edges,
    };
  },

  async searchGraph(params: {
    q: string;
    scope?: SearchScope;
    limit?: number;
    include_tests?: boolean;
  }): Promise<GraphSearchResponse> {
    const snap = requireSnapshot();
    const idx = getSnapshotIndex(snap);
    const scope = params.scope ?? 'all';
    const limit = Math.max(1, Math.min(100, params.limit ?? 25));
    const query = params.q.trim();
    if (!query) {
      return { query: '', scope, total_matches: 0, results: [] };
    }
    const fullLower = query.toLowerCase();
    const tokens = query
      .split(/[\s,;|()[\]]+/)
      .map((t) => t.trim().toLowerCase())
      .filter(Boolean);

    const scoreCandidate = (hay: {
      exactNames: string[];
      primaryNames: string[];
      altLabels: string[];
      contractKeys: string[];
      repoPath?: string;
      descriptions: string[];
      synthSummary?: string;
    }): { score: number; reason: string } | null => {
      let score = 0;
      let bestPrio = 0;
      let bestReason = 'Matched summary';
      const note = (prio: number, reason: string) => {
        if (prio > bestPrio) {
          bestPrio = prio;
          bestReason = reason;
        }
      };
      if (hay.exactNames.some((s) => s.trim().toLowerCase() === fullLower)) {
        score += 120;
        note(7, 'Exact name match');
      }
      for (const tok of tokens) {
        let matched = false;
        if (hay.primaryNames.some((s) => s.toLowerCase().includes(tok))) {
          score += 40;
          note(6, 'Matched name');
          matched = true;
        }
        if (hay.altLabels.some((s) => s.toLowerCase().includes(tok))) {
          score += 30;
          note(5, 'Matched alternate label');
          matched = true;
        }
        if (hay.contractKeys.some((s) => s.toLowerCase().includes(tok))) {
          score += 28;
          note(4, 'Matched API/DB contract');
          matched = true;
        }
        if (hay.repoPath && hay.repoPath.toLowerCase().includes(tok)) {
          score += 20;
          note(3, 'Matched file path');
          matched = true;
        }
        if (hay.descriptions.some((s) => s.toLowerCase().includes(tok))) {
          score += 15;
          note(2, 'Matched description');
          matched = true;
        }
        if (hay.synthSummary && hay.synthSummary.toLowerCase().includes(tok)) {
          score += 8;
          note(1, 'Matched summary');
          matched = true;
        }
        if (!matched) return null;
      }
      return score > 0 ? { score, reason: bestReason } : null;
    };

    const ranked: Array<{ score: number; item: SearchResultItem }> = [];

    if (scope === 'all' || scope === 'concept') {
      for (const c of snap.concepts) {
        const match = scoreCandidate({
          exactNames: [c.pref_label],
          primaryNames: [c.pref_label, c.iri],
          altLabels: c.alt_labels ?? [],
          contractKeys: [],
          descriptions: c.definition ? [c.definition] : [],
          synthSummary: c.summary_source === 'synthesized' ? c.summary : undefined,
        });
        if (!match) continue;
        const parentIri = (c.broader_iris ?? []).find((b) => idx.conceptByIri.has(b));
        ranked.push({
          score: match.score,
          item: {
            id: c.iri,
            kind: 'domain_concept',
            display_name: c.pref_label,
            label: c.pref_label,
            summary: c.summary,
            summary_source: c.summary_source,
            navigation_level: 1,
            parent_concept_iri: parentIri,
            parent_concept_label: parentIri
              ? idx.conceptByIri.get(parentIri)?.pref_label
              : undefined,
            badges: c.badges,
            match_reason: match.reason,
          },
        });
      }
    }

    if (scope === 'all' || scope === 'module') {
      for (const m of snap.modules) {
        const match = scoreCandidate({
          exactNames: [m.repo_path, m.display_name],
          primaryNames: [m.repo_path, m.display_name],
          altLabels: [],
          contractKeys: m.contract_keys,
          repoPath: m.repo_path,
          descriptions: m.summary && m.summary_source !== 'synthesized' ? [m.summary] : [],
          synthSummary: m.summary_source === 'synthesized' ? m.summary : undefined,
        });
        if (!match) continue;
        const parentConceptIri = m.domain_concepts[0];
        ranked.push({
          score: match.score,
          item: {
            id: m.iri,
            kind: 'module',
            entity_kind: 'Module',
            display_name: m.display_name,
            label: m.repo_path,
            summary: m.summary,
            summary_source: m.summary_source,
            repo_path: m.repo_path,
            navigation_level: 2,
            parent_concept_iri: parentConceptIri,
            parent_concept_label: parentConceptIri
              ? idx.conceptByIri.get(parentConceptIri)?.pref_label ?? parentConceptIri
              : undefined,
            badges: m.badges,
            match_reason: match.reason,
          },
        });
      }
    }

    if (scope === 'all' || scope === 'symbol') {
      for (const e of snap.entities) {
        const match = scoreCandidate({
          exactNames: [e.qualified_name, e.display_name],
          primaryNames: [e.qualified_name, e.display_name],
          altLabels: [],
          contractKeys: e.contract_keys,
          repoPath: e.repo_path,
          descriptions: e.summary && e.summary_source !== 'synthesized' ? [e.summary] : [],
          synthSummary: e.summary_source === 'synthesized' ? e.summary : undefined,
        });
        if (!match) continue;
        const parentConceptIri = e.domain_concepts[0];
        const parentMod = e.enclosing_module ? idx.moduleByIri.get(e.enclosing_module) : undefined;
        ranked.push({
          score: match.score,
          item: {
            id: e.iri,
            kind: kindSlugForEntityKind(e.entity_kind),
            entity_kind: e.entity_kind,
            display_name: e.display_name,
            label: e.qualified_name,
            summary: e.summary,
            summary_source: e.summary_source,
            repo_path: e.repo_path,
            navigation_level: 3,
            parent_concept_iri: parentConceptIri,
            parent_concept_label: parentConceptIri
              ? idx.conceptByIri.get(parentConceptIri)?.pref_label ?? parentConceptIri
              : undefined,
            parent_module_iri: parentMod?.iri,
            parent_module_label: parentMod?.display_name,
            badges: e.badges,
            match_reason: match.reason,
          },
        });
      }
    }

    ranked.sort((a, b) => {
      if (b.score !== a.score) return b.score - a.score;
      if (a.item.navigation_level !== b.item.navigation_level) {
        return a.item.navigation_level - b.item.navigation_level;
      }
      const d = a.item.display_name.localeCompare(b.item.display_name);
      return d !== 0 ? d : a.item.id.localeCompare(b.item.id);
    });

    return {
      query,
      scope,
      total_matches: ranked.length,
      results: ranked.slice(0, limit).map((r) => r.item),
    };
  },

  async getFlow(params: {
    iri: string;
    direction?: FlowDirection;
    depth?: number;
    include_heuristic?: boolean;
  }): Promise<FlowGraphResponse> {
    const snap = requireSnapshot();
    const idx = getSnapshotIndex(snap);
    const target = resolveTarget(idx, params.iri.trim());
    const direction: FlowDirection = params.direction ?? 'both';
    const depth = Math.max(1, Math.min(4, params.depth ?? 3));
    const includeHeuristic = Boolean(params.include_heuristic);

    const distances = new Map<string, number>();
    const viaVerbs = new Map<string, string>();
    for (const seed of target.seedEntities) {
      distances.set(seed, 0);
    }

    const allowFlowEdge = (src: string, dst: string) =>
      target.allowModules || (!idx.moduleByIri.has(src) && !idx.moduleByIri.has(dst));

    const noteDistance = (nodeId: string, dist: number, verb: string) => {
      const existing = distances.get(nodeId);
      if (existing === undefined || Math.abs(dist) < Math.abs(existing)) {
        distances.set(nodeId, dist);
        viaVerbs.set(nodeId, verb);
      }
    };

    if (direction === 'upstream' || direction === 'both') {
      const seen = new Set(target.seedEntities);
      const queue: Array<[string, number]> = Array.from(target.seedEntities).map((s) => [s, 0]);
      while (queue.length > 0) {
        const [curr, d] = queue.shift()!;
        if (d >= depth) continue;
        for (const rel of idx.inboundStruct.get(curr) ?? []) {
          if (rel.confidence === 'heuristic' && !includeHeuristic) continue;
          if (allowFlowEdge(rel.source, rel.target) && !seen.has(rel.source)) {
            seen.add(rel.source);
            const normKind = rel.kind === 'calls' ? 'calls' : 'depends_on';
            noteDistance(rel.source, -(d + 1), edgeVerbLabel(idx, normKind, rel.target, []));
            queue.push([rel.source, d + 1]);
          }
        }
        for (const ce of idx.inboundContract.get(curr) ?? []) {
          if (allowFlowEdge(ce.source, ce.target) && !seen.has(ce.source)) {
            seen.add(ce.source);
            noteDistance(
              ce.source,
              -(d + 1),
              edgeVerbLabel(idx, 'communicates_via', ce.target, ce.contract_keys),
            );
            queue.push([ce.source, d + 1]);
          }
        }
      }
    }

    if (direction === 'downstream' || direction === 'both') {
      const seen = new Set(target.seedEntities);
      const queue: Array<[string, number]> = Array.from(target.seedEntities).map((s) => [s, 0]);
      while (queue.length > 0) {
        const [curr, d] = queue.shift()!;
        if (d >= depth) continue;
        for (const rel of idx.outboundStruct.get(curr) ?? []) {
          if (rel.confidence === 'heuristic' && !includeHeuristic) continue;
          if (allowFlowEdge(rel.source, rel.target) && !seen.has(rel.target)) {
            seen.add(rel.target);
            const normKind = rel.kind === 'calls' ? 'calls' : 'depends_on';
            noteDistance(rel.target, d + 1, edgeVerbLabel(idx, normKind, rel.target, []));
            queue.push([rel.target, d + 1]);
          }
        }
        for (const ce of idx.outboundContract.get(curr) ?? []) {
          if (allowFlowEdge(ce.source, ce.target) && !seen.has(ce.target)) {
            seen.add(ce.target);
            noteDistance(
              ce.target,
              d + 1,
              edgeVerbLabel(idx, 'communicates_via', ce.target, ce.contract_keys),
            );
            queue.push([ce.target, d + 1]);
          }
        }
      }
    }

    const flowNodes: Array<HierarchyNode & { step_distance: number }> = [];
    for (const [nodeId, stepDistance] of distances.entries()) {
      const mod = idx.moduleByIri.get(nodeId);
      if (mod) {
        flowNodes.push({ ...buildModuleHierarchyNode(mod, stepDistance === 0), step_distance: stepDistance });
        continue;
      }
      const ent = idx.entityByIri.get(nodeId);
      if (ent) {
        flowNodes.push({ ...buildEntityHierarchyNode(ent, stepDistance === 0), step_distance: stepDistance });
        continue;
      }
      const ext = idx.extSymByIri.get(nodeId);
      if (ext) {
        flowNodes.push({ ...buildExternalSymbolHierarchyNode(ext), step_distance: stepDistance });
      }
    }

    const nodeIds = new Set(flowNodes.map((n) => n.id));
    const flowEdges: FlowEdge[] = [];
    for (const src of nodeIds) {
      for (const rel of idx.outboundStruct.get(src) ?? []) {
        if (rel.confidence === 'heuristic' && !includeHeuristic) continue;
        if (allowFlowEdge(rel.source, rel.target) && nodeIds.has(rel.target)) {
          const normKind = rel.kind === 'calls' ? 'calls' : 'depends_on';
          flowEdges.push({
            id: `edge:${normKind}:${rel.confidence}:${rel.source}->${rel.target}`,
            source: rel.source,
            target: rel.target,
            kind: normKind,
            confidence: rel.confidence,
            weight: 1,
            verb_label: edgeVerbLabel(idx, normKind, rel.target, []),
          });
        }
      }
      for (const ce of idx.outboundContract.get(src) ?? []) {
        if (allowFlowEdge(ce.source, ce.target) && nodeIds.has(ce.target)) {
          flowEdges.push({
            id: `edge:communicates_via:${ce.source}->${ce.target}`,
            source: ce.source,
            target: ce.target,
            kind: 'communicates_via',
            confidence: 'resolved',
            weight: 1,
            contract_keys: ce.contract_keys,
            verb_label: edgeVerbLabel(idx, 'communicates_via', ce.target, ce.contract_keys),
          });
        }
      }
    }

    flowNodes.sort((a, b) => a.id.localeCompare(b.id));
    const dedupEdges = Array.from(new Map(flowEdges.map((e) => [e.id, e])).values()).sort((a, b) =>
      a.id.localeCompare(b.id),
    );

    let keptNodes = flowNodes;
    let keptEdges = dedupEdges;
    let truncated = false;
    let hiddenNodeCount = 0;
    let hiddenEdgeCount = 0;

    if (flowNodes.length + dedupEdges.length > MAX_VISIBLE_ITEMS) {
      truncated = true;
      keptNodes = [...flowNodes]
        .sort((a, b) => Math.abs(a.step_distance) - Math.abs(b.step_distance) || a.id.localeCompare(b.id))
        .slice(0, Math.min(MAX_FLOW_VISIBLE_NODES, flowNodes.length))
        .sort((a, b) => a.id.localeCompare(b.id));
      const keptIds = new Set(keptNodes.map((n) => n.id));
      keptEdges = dedupEdges
        .filter((e) => keptIds.has(e.source) && keptIds.has(e.target))
        .slice(0, Math.max(0, MAX_VISIBLE_ITEMS - keptNodes.length));
      hiddenNodeCount = Math.max(0, flowNodes.length - keptNodes.length);
      hiddenEdgeCount = Math.max(0, dedupEdges.length - keptEdges.length);
    }

    const upstreamSteps: FlowStepSummary[] = [];
    const downstreamSteps: FlowStepSummary[] = [];
    for (const n of keptNodes) {
      const step: FlowStepSummary = {
        node_id: n.id,
        display_name: n.display_name ?? n.label,
        kind: n.kind,
        distance: n.step_distance,
        summary: n.summary,
        repo_path: n.repo_path,
        via_verb: viaVerbs.get(n.id),
      };
      if (n.step_distance < 0) upstreamSteps.push(step);
      else if (n.step_distance > 0) downstreamSteps.push(step);
    }
    upstreamSteps.sort(
      (a, b) => Math.abs(a.distance) - Math.abs(b.distance) || a.display_name.localeCompare(b.display_name),
    );
    downstreamSteps.sort(
      (a, b) => a.distance - b.distance || a.display_name.localeCompare(b.display_name),
    );

    return {
      focal_iri: target.focalIri,
      focal_label: target.focalLabel,
      direction,
      depth,
      include_heuristic: includeHeuristic,
      total_visible_items: keptNodes.length + keptEdges.length,
      truncated,
      hidden_node_count: hiddenNodeCount,
      hidden_edge_count: hiddenEdgeCount,
      nodes: keptNodes,
      edges: keptEdges,
      upstream_steps: upstreamSteps,
      downstream_steps: downstreamSteps,
    };
  },

  async getImpact(params: {
    iri: string;
    depth?: number;
    include_heuristic?: boolean;
  }): Promise<ImpactAnalysisResponse> {
    const snap = requireSnapshot();
    const idx = getSnapshotIndex(snap);
    const target = resolveTarget(idx, params.iri.trim());
    const depth = Math.max(1, Math.min(4, params.depth ?? 3));
    const includeHeuristic = Boolean(params.include_heuristic);

    const callerDistances = new Map<string, number>();
    const visited = new Set<string>(target.seedEntities);
    const queue: Array<[string, number]> = Array.from(target.seedEntities).map((s) => [s, 0]);
    const allowEdge = (src: string, dst: string) =>
      target.allowModules || (!idx.moduleByIri.has(src) && !idx.moduleByIri.has(dst));

    while (queue.length > 0) {
      const [curr, d] = queue.shift()!;
      if (d >= depth) continue;
      for (const rel of idx.inboundStruct.get(curr) ?? []) {
        if (rel.confidence === 'heuristic' && !includeHeuristic) continue;
        if (allowEdge(rel.source, rel.target) && !visited.has(rel.source)) {
          visited.add(rel.source);
          callerDistances.set(rel.source, d + 1);
          queue.push([rel.source, d + 1]);
        }
      }
      for (const ce of idx.inboundContract.get(curr) ?? []) {
        if (allowEdge(ce.source, ce.target) && !visited.has(ce.source)) {
          visited.add(ce.source);
          callerDistances.set(ce.source, d + 1);
          queue.push([ce.source, d + 1]);
        }
      }
    }

    const directCallerIds = new Set<string>();
    for (const [id, dist] of callerDistances.entries()) {
      if (dist === 1) directCallerIds.add(id);
    }

    const capCounts = new Map<string, Set<string>>();
    const modCounts = new Map<string, Set<string>>();
    const affectedEndpoints: ImpactEntityRef[] = [];
    const impactedClasses = new Set<string>();

    for (const entIri of visited) {
      const ent = idx.entityByIri.get(entIri);
      if (!ent) continue;
      impactedClasses.add(`https://grafr.dev/ontology/core#${ent.entity_kind}`);
      impactedClasses.add('https://grafr.dev/ontology/core#CodeEntity');
      for (const cid of ent.domain_concepts) {
        let s = capCounts.get(cid);
        if (!s) {
          s = new Set();
          capCounts.set(cid, s);
        }
        s.add(entIri);
      }
      if (ent.enclosing_module) {
        impactedClasses.add('https://grafr.dev/ontology/core#Module');
        let ms = modCounts.get(ent.enclosing_module);
        if (!ms) {
          ms = new Set();
          modCounts.set(ent.enclosing_module, ms);
        }
        ms.add(entIri);
        for (const cid of idx.moduleByIri.get(ent.enclosing_module)?.domain_concepts ?? []) {
          let s = capCounts.get(cid);
          if (!s) {
            s = new Set();
            capCounts.set(cid, s);
          }
          s.add(entIri);
        }
      }
      if (ent.entity_kind === 'Endpoint') {
        affectedEndpoints.push({
          entity_iri: ent.iri,
          display_name: ent.display_name,
          entity_kind: ent.entity_kind,
          repo_path: ent.repo_path,
          summary: ent.summary,
          contract_keys: ent.contract_keys,
        });
      }
    }
    affectedEndpoints.sort((a, b) => a.display_name.localeCompare(b.display_name));

    const affectedCapabilities: ImpactCapabilitySummary[] = Array.from(capCounts.entries())
      .map(([conceptIri, ents]) => {
        const rec = idx.conceptByIri.get(conceptIri);
        return {
          concept_iri: conceptIri,
          label: rec?.pref_label ?? friendlyEndpointLabel(conceptIri),
          definition: rec?.definition,
          affected_entity_count: ents.size,
        };
      })
      .sort(
        (a, b) =>
          b.affected_entity_count - a.affected_entity_count || a.label.localeCompare(b.label),
      );

    const affectedModules: ImpactModuleSummary[] = Array.from(modCounts.entries())
      .map(([moduleIri, ents]) => ({
        module_iri: moduleIri,
        repo_path: idx.moduleByIri.get(moduleIri)?.repo_path ?? friendlyEndpointLabel(moduleIri),
        affected_entity_count: ents.size,
      }))
      .sort(
        (a, b) =>
          b.affected_entity_count - a.affected_entity_count ||
          a.repo_path.localeCompare(b.repo_path),
      );

    const directCallers: ImpactEntityRef[] = Array.from(directCallerIds)
      .map((id) => idx.entityByIri.get(id))
      .filter((e): e is PortalEntity => Boolean(e))
      .map((ent) => ({
        entity_iri: ent.iri,
        display_name: ent.display_name,
        entity_kind: ent.entity_kind,
        repo_path: ent.repo_path,
        summary: ent.summary,
        contract_keys: ent.contract_keys,
      }))
      .sort((a, b) => a.display_name.localeCompare(b.display_name));

    const applicableInvariants: ArchitecturalInvariantSummary[] = snap.guardrails
      .filter(
        (g) =>
          g.target_classes.length === 0 ||
          g.target_classes.some((tc) => impactedClasses.has(`https://grafr.dev/ontology/core#${tc}`)),
      )
      .map((g) => ({
        shape_iri: g.shape_iri,
        relative_file: g.relative_file,
        target_classes: g.target_classes,
        messages: [g.description],
      }));

    const capN = affectedCapabilities.length;
    const epN = affectedEndpoints.length;
    const modN = affectedModules.length;
    const transN = callerDistances.size;
    const riskLevel =
      capN >= 3 || epN >= 2 || transN >= 8
        ? 'high'
        : capN >= 2 || epN >= 1 || transN >= 3
          ? 'medium'
          : 'low';

    return {
      target_iri: target.focalIri,
      target_label: target.focalLabel,
      target_kind: target.focalKind,
      risk_level: riskLevel,
      risk_summary: `Changing ${target.focalLabel} affects ${transN} dependent ${transN === 1 ? 'caller' : 'callers'} across ${capN} ${capN === 1 ? 'capability' : 'capabilities'}, ${epN} API ${epN === 1 ? 'endpoint' : 'endpoints'}, and ${modN} ${modN === 1 ? 'component' : 'components'}.`,
      direct_caller_count: directCallerIds.size,
      transitive_caller_count: transN,
      affected_capabilities: affectedCapabilities,
      affected_endpoints: affectedEndpoints,
      affected_modules: affectedModules,
      direct_callers: directCallers,
      applicable_invariants: applicableInvariants,
    };
  },

  async getNeighborhood(params: {
    iri: string;
    hops: number;
    include_heuristic: boolean;
  }): Promise<NeighborhoodResponse> {
    const snap = requireSnapshot();
    const idx = getSnapshotIndex(snap);
    const target = resolveTarget(idx, params.iri.trim());
    const hops = Math.max(0, Math.min(3, params.hops));

    const seedEntities = Array.from(target.seedEntities).sort();
    const visited = new Set<string>(seedEntities);
    const queue: Array<[string, number]> = seedEntities.map((s) => [s, 0]);
    while (queue.length > 0) {
      const [curr, d] = queue.shift()!;
      if (d >= hops) continue;
      for (const rel of idx.outboundStruct.get(curr) ?? []) {
        if (rel.confidence === 'heuristic' && !params.include_heuristic) continue;
        if (!visited.has(rel.target)) {
          visited.add(rel.target);
          queue.push([rel.target, d + 1]);
        }
      }
      for (const rel of idx.inboundStruct.get(curr) ?? []) {
        if (rel.confidence === 'heuristic' && !params.include_heuristic) continue;
        if (!visited.has(rel.source)) {
          visited.add(rel.source);
          queue.push([rel.source, d + 1]);
        }
      }
      for (const ce of idx.outboundContract.get(curr) ?? []) {
        if (!visited.has(ce.target)) {
          visited.add(ce.target);
          queue.push([ce.target, d + 1]);
        }
      }
      for (const ce of idx.inboundContract.get(curr) ?? []) {
        if (!visited.has(ce.source)) {
          visited.add(ce.source);
          queue.push([ce.source, d + 1]);
        }
      }
    }

    const entities: NeighborhoodEntity[] = [];
    const badgesByIri: Record<string, HealthBadge[]> = {};
    const referencedConcepts = new Set<string>();
    if (target.focalKind === 'domain_concept') {
      referencedConcepts.add(target.focalIri);
    }

    for (const iri of visited) {
      const mod = idx.moduleByIri.get(iri);
      if (mod) {
        for (const cid of mod.domain_concepts) referencedConcepts.add(cid);
        badgesByIri[iri] = mod.badges;
        entities.push({
          entity_iri: mod.iri,
          entity_kind: 'Module',
          repo_path: mod.repo_path,
          qualified_name: mod.repo_path,
          language: mod.language,
          visibility: 'pub',
          signature: '',
          interface_fingerprint: '',
          doc_summary: mod.summary,
          architectural_roles: mod.roles,
          contract_keys: mod.contract_keys,
          semantic_bindings: mod.domain_concepts.map((cid) => ({
            binding_iri: `urn:grafr:binding:${mod.iri}->${cid}`,
            concept_iri: cid,
            concept_pref_label: idx.conceptByIri.get(cid)?.pref_label,
            curation_state: mod.badges.includes('curated') ? 'curated' : 'inferred',
            drift_state: mod.badges.includes('drifted') ? 'drifted' : 'verified',
            interface_fingerprint: '',
          })),
          linked_test_count: mod.linked_test_count,
          badges: mod.badges,
        });
        continue;
      }
      const ent = idx.entityByIri.get(iri);
      if (ent) {
        for (const cid of ent.domain_concepts) referencedConcepts.add(cid);
        badgesByIri[iri] = ent.badges;
        entities.push({
          entity_iri: ent.iri,
          entity_kind: ent.entity_kind,
          repo_path: ent.repo_path,
          qualified_name: ent.qualified_name,
          language: ent.language,
          visibility: ent.visibility,
          signature: ent.signature ?? '',
          interface_fingerprint: '',
          doc_summary: ent.summary,
          start_line: ent.start_line,
          end_line: ent.end_line,
          architectural_roles: ent.roles,
          contract_keys: ent.contract_keys,
          semantic_bindings: ent.domain_concepts.map((cid) => ({
            binding_iri: `urn:grafr:binding:${ent.iri}->${cid}`,
            concept_iri: cid,
            concept_pref_label: idx.conceptByIri.get(cid)?.pref_label,
            curation_state: ent.badges.includes('curated') ? 'curated' : 'inferred',
            drift_state: ent.badges.includes('drifted') ? 'drifted' : 'verified',
            interface_fingerprint: '',
          })),
          linked_test_count: ent.linked_test_count,
          badges: ent.badges,
        });
      }
    }

    const externalSymbols = Array.from(visited)
      .map((id) => idx.extSymByIri.get(id))
      .filter((e): e is PortalExternalSymbol => Boolean(e))
      .map((ext) => ({
        symbol_iri: ext.iri,
        ecosystem: ext.ecosystem,
        package_name: ext.package_name,
        qualified_name: ext.qualified_name,
      }));

    const relations = [];
    const contractLinks = [];
    for (const src of visited) {
      for (const rel of idx.outboundStruct.get(src) ?? []) {
        if (rel.confidence === 'heuristic' && !params.include_heuristic) continue;
        if (visited.has(rel.target)) {
          relations.push({
            source_iri: rel.source,
            target_iri: rel.target,
            relation_kind: rel.kind,
            resolution_confidence: rel.confidence,
          });
        }
      }
      for (const ce of idx.outboundContract.get(src) ?? []) {
        if (visited.has(ce.target)) {
          contractLinks.push({
            source_iri: ce.source,
            target_iri: ce.target,
            shared_contract_keys: ce.contract_keys,
          });
        }
      }
    }

    const inboundCallers = [];
    for (const dst of seedEntities) {
      for (const rel of idx.inboundStruct.get(dst) ?? []) {
        if (rel.confidence === 'heuristic' && !params.include_heuristic) continue;
        const srcEnt = idx.entityByIri.get(rel.source);
        if (srcEnt && rel.source !== dst) {
          inboundCallers.push({
            entity_iri: srcEnt.iri,
            entity_kind: srcEnt.entity_kind,
            repo_path: srcEnt.repo_path,
            qualified_name: srcEnt.qualified_name,
            signature: srcEnt.signature ?? '',
            relation_kind: rel.kind,
            target_iri: dst,
          });
        }
      }
      for (const ce of idx.inboundContract.get(dst) ?? []) {
        const srcEnt = idx.entityByIri.get(ce.source);
        if (srcEnt && ce.source !== dst) {
          inboundCallers.push({
            entity_iri: srcEnt.iri,
            entity_kind: srcEnt.entity_kind,
            repo_path: srcEnt.repo_path,
            qualified_name: srcEnt.qualified_name,
            signature: srcEnt.signature ?? '',
            relation_kind: ce.predicates[0] ?? 'communicatesVia',
            target_iri: dst,
          });
        }
      }
    }

    const domainConcepts = Array.from(referencedConcepts)
      .map((cid) => idx.conceptByIri.get(cid))
      .filter((c): c is PortalConcept => Boolean(c))
      .map((c) => {
        const bound = Array.from(idx.entitiesByConcept.get(c.iri) ?? []);
        badgesByIri[c.iri] = c.badges;
        return {
          concept_iri: c.iri,
          pref_label: c.pref_label,
          alt_labels: c.alt_labels ?? [],
          definition: c.definition,
          broader_iris: c.broader_iris ?? [],
          curation_state: c.curation_state,
          bound_entity_count: bound.length,
          bound_entities: bound,
        };
      });

    const friendlyViolations: FriendlyViolation[] = [];
    for (const ent of entities) {
      if (ent.badges.includes('gate_failed')) {
        friendlyViolations.push({
          focus_node: ent.entity_iri,
          display_name: friendlyEndpointLabel(ent.entity_iri),
          capability_label: ent.semantic_bindings[0]?.concept_pref_label ?? null,
          repo_path: ent.repo_path,
          start_line: ent.start_line ?? null,
          constraint_component: 'SnapshotGuardrail',
          plain_message: `${friendlyEndpointLabel(ent.entity_iri)} was flagged by an active architectural guardrail in this snapshot.`,
          remediation_hint: sanitizeGrafrText(
            snap.guardrails[0]?.description ?? 'Review active architectural guardrails.',
          ),
        });
      }
    }

    const linkedTestCount =
      idx.conceptByIri.get(target.focalIri)?.linked_test_count ??
      idx.moduleByIri.get(target.focalIri)?.linked_test_count ??
      idx.entityByIri.get(target.focalIri)?.linked_test_count ??
      0;

    return {
      iri: params.iri,
      resolved_target_kind: target.focalKind,
      hops,
      include_heuristic: params.include_heuristic,
      seed_entities: seedEntities,
      entities,
      external_symbols: externalSymbols,
      relations,
      contract_links: contractLinks,
      inbound_callers: inboundCallers,
      domain_concepts: domainConcepts,
      active_change_operations: [],
      shacl_violations: [],
      friendly_violations: friendlyViolations,
      linked_test_count: linkedTestCount,
      badges_by_iri: badgesByIri,
    };
  },

  async getEntitySource(params: {
    iri: string;
    context_lines?: number;
  }): Promise<EntitySourceResponse> {
    const snap = requireSnapshot();
    const idx = getSnapshotIndex(snap);
    const ent = idx.entityByIri.get(params.iri);
    const mod = idx.moduleByIri.get(params.iri);

    if (snap.redacted) {
      return {
        iri: params.iri,
        repo_path: ent?.repo_path ?? mod?.repo_path ?? '',
        language: ent?.language ?? mod?.language ?? 'text',
        start_line: 1,
        end_line: 1,
        highlight_start_line: 1,
        highlight_end_line: 1,
        snippet: 'Source code hidden in Executive Privacy Mode',
        truncated: false,
      };
    }

    const existing = snap.source_snippets[params.iri];
    if (existing) {
      return existing;
    }

    return {
      iri: params.iri,
      repo_path: ent?.repo_path ?? mod?.repo_path ?? '',
      language: ent?.language ?? mod?.language ?? 'text',
      start_line: 1,
      end_line: 1,
      highlight_start_line: 1,
      highlight_end_line: 1,
      snippet: 'Source code hidden in Executive Privacy Mode',
      truncated: false,
    };
  },

  async getShapes(): Promise<ShapesListReport> {
    const snap = requireSnapshot();
    const byFile = new Map<string, string[]>();
    for (const g of snap.guardrails) {
      const list = byFile.get(g.relative_file) ?? [];
      list.push(g.shape_iri);
      byFile.set(g.relative_file, list);
    }
    return {
      files: Array.from(byFile.entries()).map(([relative_path, node_shapes]) => ({
        relative_path,
        node_shapes,
        triple_count: node_shapes.length * 4,
      })),
      builtin_templates: [],
    };
  },

  async getPlanBrief(): Promise<PlanBriefResponse> {
    const snap = requireSnapshot();
    return (
      snap.active_plan_brief ?? {
        active: false,
        total_operations: 0,
        satisfied_count: 0,
        unsatisfied_count: 0,
        scope_summary: 'No active Change Plan operations in this read-only snapshot.',
        affected_capabilities: [],
        affected_modules: [],
        agent_prompt: '',
        markdown_spec: '',
      }
    );
  },

  async getPlan(include_heuristic = false): Promise<ReconciliationPlanReport> {
    const snap = requireSnapshot();
    const brief = snap.active_plan_brief;
    return {
      active: Boolean(brief?.active),
      all_satisfied: brief ? brief.unsatisfied_count === 0 : true,
      include_heuristic,
      total_operations: brief?.total_operations ?? 0,
      satisfied_count: brief?.satisfied_count ?? 0,
      unsatisfied_count: brief?.unsatisfied_count ?? 0,
      unsatisfied_operations: [],
      satisfied_operations: [],
      intent_specs: [],
      affected_callers: [],
      domain_concepts: [],
      architectural_invariants: snap.guardrails.map((g) => ({
        shape_iri: g.shape_iri,
        relative_file: g.relative_file,
        target_classes: g.target_classes,
        messages: [g.description],
      })),
    };
  },

  async fetchGraphOverview(): Promise<ExecutiveOverviewResponse> {
    const snap = requireSnapshot();
    return {
      executive_summary: snap.executive_summary,
      capabilities: snap.concepts,
      data_access_matrix: snap.data_access_matrix,
      vendor_footprint: snap.vendor_footprint,
      guardrails: snap.guardrails,
    };
  },

  async fetchGraphPaths(params: {
    from: string;
    to: string;
    max_depth?: number;
    include_heuristic?: boolean;
  }): Promise<PathFinderResponse> {
    const snap = requireSnapshot();
    const idx = getSnapshotIndex(snap);
    const fromRaw = params.from.trim();
    const toRaw = params.to.trim();
    if (!fromRaw || !toRaw) {
      throw new ApiError(400, 'Both `from` and `to` parameters must be non-empty');
    }
    const maxDepth = Math.max(1, Math.min(10, params.max_depth ?? 6));
    const includeHeuristic = Boolean(params.include_heuristic);

    const fromTarget = resolveTarget(idx, fromRaw);
    const toTarget = resolveTarget(idx, toRaw);

    if (fromTarget.focalIri === toTarget.focalIri) {
      return {
        from_iri: fromTarget.focalIri,
        to_iri: toTarget.focalIri,
        max_depth: maxDepth,
        found: true,
        paths: [],
        highlight_iris: [fromTarget.focalIri],
      };
    }

    // Direct overlap check (e.g. Concept -> Entity inside Concept)
    for (const seed of fromTarget.seedEntities) {
      if (toTarget.seedEntities.has(seed)) {
        const label = displayLabelForIri(idx, seed);
        const step: PathStep = {
          source_iri: fromTarget.focalIri,
          source_label: fromTarget.focalLabel,
          target_iri: seed,
          target_label: label,
          predicate: 'contains',
          confidence: 'resolved',
          plain_explanation: `${fromTarget.focalLabel} contains ${label}`,
        };
        const hi = new Set<string>([fromTarget.focalIri, toTarget.focalIri, seed]);
        const mod = idx.entityByIri.get(seed)?.enclosing_module;
        if (mod) hi.add(mod);
        return {
          from_iri: fromTarget.focalIri,
          to_iri: toTarget.focalIri,
          max_depth: maxDepth,
          found: true,
          paths: [{ steps: [step], summary: step.plain_explanation }],
          highlight_iris: Array.from(hi).sort(),
        };
      }
    }

    interface PathAdjEdge {
      target: string;
      predicate: string;
      confidence: string;
      contractKeys: string[];
      reverseRank: number;
    }

    const adj = new Map<string, PathAdjEdge[]>();
    const addAdj = (src: string, edge: PathAdjEdge) => {
      let list = adj.get(src);
      if (!list) {
        list = [];
        adj.set(src, list);
      }
      list.push(edge);
    };

    for (const rel of snap.relations) {
      if (rel.confidence === 'heuristic' && !includeHeuristic) continue;
      if (rel.kind.toLowerCase() === 'verifies') continue;
      addAdj(rel.source, {
        target: rel.target,
        predicate: rel.kind,
        confidence: rel.confidence,
        contractKeys: [],
        reverseRank: 0,
      });
      if (rel.kind === 'implements' || rel.kind === 'extends' || rel.kind === 'inherits') {
        addAdj(rel.target, {
          target: rel.source,
          predicate: rel.kind === 'implements' ? 'implemented_by' : 'extended_by',
          confidence: rel.confidence,
          contractKeys: [],
          reverseRank: 1,
        });
      }
    }

    for (const ce of snap.contracts) {
      const specific = ce.predicates.filter((p) => p !== 'communicatesVia');
      const preds = specific.length > 0 ? specific : ce.predicates.length > 0 ? ce.predicates : ['communicatesVia'];
      for (const pred of preds) {
        addAdj(ce.source, {
          target: ce.target,
          predicate: pred,
          confidence: 'resolved',
          contractKeys: ce.contract_keys,
          reverseRank: 0,
        });
      }
    }

    for (const ext of snap.external_symbols) {
      if (ext.iri !== ext.package_iri) {
        addAdj(ext.iri, {
          target: ext.package_iri,
          predicate: 'dependsOn',
          confidence: 'resolved',
          contractKeys: [],
          reverseRank: 0,
        });
      }
    }

    for (const list of adj.values()) {
      list.sort(
        (a, b) =>
          a.reverseRank - b.reverseRank ||
          a.predicate.localeCompare(b.predicate) ||
          a.target.localeCompare(b.target),
      );
    }

    interface BfsItem {
      curr: string;
      trail: Array<[string, PathAdjEdge]>;
      visited: Set<string>;
    }

    const rawPaths: Array<Array<[string, PathAdjEdge]>> = [];
    let bestDepth: number | null = null;
    const visitCounts = new Map<string, number>();
    const queue: BfsItem[] = [];

    for (const seed of Array.from(fromTarget.seedEntities).sort()) {
      visitCounts.set(seed, 1);
      queue.push({ curr: seed, trail: [], visited: new Set([seed]) });
    }

    let expansions = 0;
    while (queue.length > 0) {
      const item = queue.shift()!;
      expansions += 1;
      if (expansions > MAX_PATH_BFS_EXPANSIONS || rawPaths.length >= MAX_PATH_FINDER_RESULTS) {
        break;
      }
      const depth = item.trail.length;
      if (bestDepth !== null && depth > bestDepth + 1) break;
      if (depth >= maxDepth) continue;

      for (const edge of adj.get(item.curr) ?? []) {
        if (item.visited.has(edge.target)) continue;
        const nextDepth = depth + 1;
        const nextTrail: Array<[string, PathAdjEdge]> = [...item.trail, [item.curr, edge]];
        if (toTarget.seedEntities.has(edge.target)) {
          bestDepth = bestDepth === null ? nextDepth : Math.min(bestDepth, nextDepth);
          rawPaths.push(nextTrail);
          if (rawPaths.length >= MAX_PATH_FINDER_RESULTS) break;
          continue;
        }
        if (bestDepth !== null && nextDepth >= bestDepth + 1) continue;
        const vc = visitCounts.get(edge.target) ?? 0;
        if (vc >= 4) continue;
        visitCounts.set(edge.target, vc + 1);
        const nextVisited = new Set(item.visited);
        nextVisited.add(edge.target);
        queue.push({ curr: edge.target, trail: nextTrail, visited: nextVisited });
      }
    }

    const highlightSet = new Set<string>();
    const paths: GraphPath[] = [];
    const seenSummaries = new Set<string>();

    for (const trail of rawPaths) {
      const steps: PathStep[] = [];
      const explanations: string[] = [];
      for (const [srcIri, edge] of trail) {
        const srcLabel = displayLabelForIri(idx, srcIri);
        const dstLabel = displayLabelForIri(idx, edge.target);
        const plainExplanation = formatPathStepExplanation(
          srcLabel,
          dstLabel,
          edge.predicate,
          edge.contractKeys,
        );
        highlightSet.add(srcIri);
        highlightSet.add(edge.target);
        const srcMod = idx.entityByIri.get(srcIri)?.enclosing_module;
        if (srcMod) highlightSet.add(srcMod);
        const dstMod = idx.entityByIri.get(edge.target)?.enclosing_module;
        if (dstMod) highlightSet.add(dstMod);
        explanations.push(plainExplanation);
        steps.push({
          source_iri: srcIri,
          source_label: srcLabel,
          target_iri: edge.target,
          target_label: dstLabel,
          predicate: edge.predicate,
          confidence: edge.confidence,
          plain_explanation: plainExplanation,
        });
      }
      const summary = explanations.join(' → ');
      if (!seenSummaries.has(summary)) {
        seenSummaries.add(summary);
        paths.push({ steps, summary });
      }
    }

    if (paths.length > 0) {
      highlightSet.add(fromTarget.focalIri);
      highlightSet.add(toTarget.focalIri);
    }

    return {
      from_iri: fromTarget.focalIri,
      to_iri: toTarget.focalIri,
      max_depth: maxDepth,
      found: paths.length > 0,
      paths,
      highlight_iris: Array.from(highlightSet).sort(),
    };
  },
};

export const fetchHierarchy = staticApi.getHierarchy;
export const searchGraph = staticApi.searchGraph;
export const fetchFlow = staticApi.getFlow;
export const fetchImpact = staticApi.getImpact;
export const fetchNeighborhood = staticApi.getNeighborhood;
export const fetchEntitySource = staticApi.getEntitySource;
export const fetchShapes = staticApi.getShapes;
export const fetchPlanBrief = staticApi.getPlanBrief;
export const fetchPlan = staticApi.getPlan;
export const fetchGraphPaths = staticApi.fetchGraphPaths;
export const fetchGraphOverview = staticApi.fetchGraphOverview;
