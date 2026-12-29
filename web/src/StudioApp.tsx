import {
  useNodesState,
  type Connection,
  type Edge,
  type Node,
  type ReactFlowInstance,
} from '@xyflow/react';
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ApiError,
  buildEventsWebSocketUrl,
  extractAndScrubLaunchToken,
  isAbortError,
  studioApi,
} from './api';
import {
  displayNodeName,
  persistStudioMode,
  resolveInitialStudioMode,
  type StudioMode,
} from './audience';
import { ExecutiveOverviewDrawer } from './components/ExecutiveOverviewDrawer';
import { ExplorerInspector } from './components/ExplorerInspector';
import { GlobalSearchBar } from './components/GlobalSearchBar';
import { ManagerRecipesDrawer, type ManagerRecipeTab } from './components/ManagerRecipesDrawer';
import { NeighborhoodInspector } from './components/NeighborhoodInspector';
import { PlanDraftReviewCard } from './components/PlanDraftReviewCard';
import { ReviewDiffDrawer } from './components/ReviewDiffDrawer';
import { StudioCanvas } from './components/StudioCanvas';
import {
  applySparqlHighlightsToNodes,
  computeDeterministicC4Layout,
  computeDeterministicFlowLayout,
  decorateC4Edges,
  decorateFlowEdges,
  type C4EdgeData,
  type C4NodeData,
} from './layout';
import {
  getStaticSnapshot,
  isStaticPortalMode,
  tryLoadStaticSnapshotFromHttp,
} from './staticApi';
import type {
  ArchitectureDiffReport,
  C4Level,
  ControlPlaneEvent,
  DiffOverlayKind,
  EnrichJobStatus,
  ExecutiveOverviewResponse,
  FlowDirection,
  FlowEdge,
  FlowGraphResponse,
  HierarchyEdge,
  HierarchyLens,
  HierarchyNode,
  HierarchyResponse,
  InstallShapeTemplateRequest,
  NeighborhoodResponse,
  PlanDraftStatusResponse,
  PlanMutateRequest,
  PortalConcept,
  ReconciliationPlanReport,
  SearchResultItem,
  SemanticCurateRequest,
  SemanticEnrichRequest,
  SessionStatusResponse,
  ShapesListReport,
  VerificationMode,
  VerificationReport,
} from './types';

function formatSnapshotDate(raw?: string): string {
  if (!raw) {
    return 'Today';
  }
  const parsed = new Date(raw);
  if (Number.isNaN(parsed.getTime())) {
    return raw;
  }
  return parsed.toISOString().slice(0, 10);
}

const ChangePlanDrawer = lazy(() =>
  import('./components/ChangePlanDrawer').then((m) => ({ default: m.ChangePlanDrawer })),
);
const ChangeRequestComposer = lazy(() =>
  import('./components/ChangeRequestComposer').then((m) => ({ default: m.ChangeRequestComposer })),
);
const SemanticCurationDrawer = lazy(() =>
  import('./components/SemanticCurationDrawer').then((m) => ({
    default: m.SemanticCurationDrawer,
  })),
);
const ShaclShapesDrawer = lazy(() =>
  import('./components/ShaclShapesDrawer').then((m) => ({ default: m.ShaclShapesDrawer })),
);
const SparqlWorkbenchDrawer = lazy(() =>
  import('./components/SparqlWorkbenchDrawer').then((m) => ({
    default: m.SparqlWorkbenchDrawer,
  })),
);

const EMPTY_HIGHLIGHTED_IRIS = new Set<string>();
const REFRESH_COALESCE_MS = 50;

function computeNodeDiffStatus(
  node: HierarchyNode,
  diff: ArchitectureDiffReport | null,
): DiffOverlayKind | undefined {
  if (!diff) {
    return undefined;
  }
  const repoPath = node.repo_path;
  if (
    repoPath &&
    diff.out_of_scope_paths.some(
      (p) => repoPath === p || repoPath.startsWith(`${p}/`) || p.startsWith(`${repoPath}/`),
    )
  ) {
    return 'out_of_scope';
  }
  const matchesEntity = (e: { entity_iri: string; repo_path: string }) =>
    e.entity_iri === node.id ||
    ((node.kind === 'module' || node.kind === 'planned_module') &&
      Boolean(repoPath) &&
      e.repo_path === repoPath);

  if (diff.removed_entities.some(matchesEntity)) {
    return 'removed';
  }
  if (diff.interface_changed_entities.some(matchesEntity)) {
    return 'interface_changed';
  }
  if (diff.added_entities.some(matchesEntity)) {
    return 'added';
  }

  if (node.kind === 'domain_concept') {
    const labelMatches =
      diff.affected_capabilities.includes(node.label) ||
      (node.display_name ? diff.affected_capabilities.includes(node.display_name) : false);
    if (labelMatches) {
      if (diff.removed_entities.length > 0) return 'removed';
      if (diff.interface_changed_entities.length > 0) return 'interface_changed';
      if (diff.added_entities.length > 0) return 'added';
    }
  }
  return undefined;
}

interface NavScope {
  level: C4Level;
  conceptStack: Array<{ id: string; label: string }>;
  l1Parent?: { id: string; label: string };
  l2Parent?: { id: string; label: string };
  focusEntity?: { id: string; label: string };
}

export function StudioApp() {
  const [initialLaunchToken] = useState<string | null>(() => extractAndScrubLaunchToken());
  const [staticMode, setStaticMode] = useState<boolean>(() => isStaticPortalMode());
  const [mode, setMode] = useState<StudioMode>(() =>
    isStaticPortalMode() ? 'explorer' : resolveInitialStudioMode(),
  );
  const [authState, setAuthState] = useState<'bootstrapping' | 'authenticated' | 'unauthenticated'>(
    () => (isStaticPortalMode() ? 'authenticated' : 'bootstrapping'),
  );
  const [session, setSession] = useState<SessionStatusResponse | null>(() => {
    const snap = getStaticSnapshot();
    return snap ? { authenticated: true, worktree: snap.repo_name } : null;
  });
  const [authError, setAuthError] = useState<string | null>(null);
  const [manualToken, setManualToken] = useState('');
  const [wsConnected, setWsConnected] = useState(false);
  const bootstrappedRef = useRef(false);

  // C4 Navigation, Flow View & Lens state
  const [nav, setNav] = useState<NavScope>({ level: 1, conceptStack: [] });
  const [lens, setLens] = useState<HierarchyLens>('domain');
  const [includeHeuristic, setIncludeHeuristic] = useState(false);
  const [includeUtilities, setIncludeUtilities] = useState(false);
  const [includeTests, setIncludeTests] = useState(false);
  const [showNeighbors, setShowNeighbors] = useState(false);
  const [graphTick, setGraphTick] = useState(0);
  const [planTick, setPlanTick] = useState(0);
  const [shapesTick, setShapesTick] = useState(0);
  const pendingRefreshRef = useRef({ graph: false, plan: false, shapes: false });
  const refreshTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [onboardingDismissed, setOnboardingDismissed] = useState(false);
  const [enrichProgress, setEnrichProgress] = useState<EnrichJobStatus | null>(null);
  const [fitViewVersion, setFitViewVersion] = useState(0);
  const lastFitScopeKeyRef = useRef<string | null>(null);
  const hierarchyCacheRef = useRef<Map<string, HierarchyResponse>>(new Map());
  const lastGraphTickForCacheRef = useRef(0);
  const laidOutEdgesRef = useRef<{
    view: 'hierarchy' | 'flow';
    edges: HierarchyEdge[] | FlowEdge[];
  } | null>(null);
  const [hierarchyLoading, setHierarchyLoading] = useState(false);
  const [flowLoading, setFlowLoading] = useState(false);
  const [layoutLoading, setLayoutLoading] = useState(false);
  const rfInstanceRef = useRef<ReactFlowInstance<
    Node<C4NodeData, 'c4Node'>,
    Edge<C4EdgeData>
  > | null>(null);
  const selectedNodeIdRef = useRef<string | null>(null);

  const scheduleRefresh = useCallback(
    (targets: { graph?: boolean; plan?: boolean; shapes?: boolean } = {}) => {
      const wantGraph = targets.graph ?? false;
      const wantPlan = targets.plan ?? false;
      const wantShapes = targets.shapes ?? false;
      if (!wantGraph && !wantPlan && !wantShapes) {
        pendingRefreshRef.current.graph = true;
        pendingRefreshRef.current.plan = true;
        pendingRefreshRef.current.shapes = true;
      } else {
        if (wantGraph) pendingRefreshRef.current.graph = true;
        if (wantPlan) pendingRefreshRef.current.plan = true;
        if (wantShapes) pendingRefreshRef.current.shapes = true;
      }
      if (refreshTimerRef.current !== null) {
        return;
      }
      refreshTimerRef.current = setTimeout(() => {
        refreshTimerRef.current = null;
        const pending = pendingRefreshRef.current;
        pendingRefreshRef.current = { graph: false, plan: false, shapes: false };
        if (pending.graph) {
          setGraphTick((t) => t + 1);
        }
        if (pending.plan) {
          setPlanTick((t) => t + 1);
        }
        if (pending.shapes) {
          setShapesTick((t) => t + 1);
        }
      }, REFRESH_COALESCE_MS);
    },
    [],
  );

  useEffect(() => {
    return () => {
      if (refreshTimerRef.current !== null) {
        clearTimeout(refreshTimerRef.current);
        refreshTimerRef.current = null;
      }
    };
  }, []);

  const [canvasView, setCanvasView] = useState<'hierarchy' | 'flow'>('hierarchy');
  const [flowTarget, setFlowTarget] = useState<{ id: string; label: string } | null>(null);
  const [flowDirection, setFlowDirection] = useState<FlowDirection>('both');
  const [flowDepth, setFlowDepth] = useState(2);
  const [flowData, setFlowData] = useState<FlowGraphResponse | null>(null);
  const [flowError, setFlowError] = useState<string | null>(null);

  // Graph & Layout state
  const [hierarchy, setHierarchy] = useState<HierarchyResponse | null>(null);
  const [plan, setPlan] = useState<ReconciliationPlanReport | null>(null);
  const [shapes, setShapes] = useState<ShapesListReport | null>(null);
  const [rfNodes, setRfNodes, onNodesChange] = useNodesState<Node<C4NodeData, 'c4Node'>>([]);
  const [rfEdges, setRfEdges] = useState<Array<Edge<C4EdgeData>>>([]);
  const [layoutMeta, setLayoutMeta] = useState({
    truncated: false,
    hiddenNodeCount: 0,
    hiddenEdgeCount: 0,
  });
  const [graphError, setGraphError] = useState<string | null>(null);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  // Inspector, Drawers & SPARQL / Path highlight state
  const [activeDrawer, setActiveDrawer] = useState<
    | 'none'
    | 'overview'
    | 'recipes'
    | 'plan'
    | 'composer'
    | 'semantic'
    | 'shapes'
    | 'sparql'
    | 'review'
  >(() => (isStaticPortalMode() ? 'overview' : 'none'));
  const [recipesTab, setRecipesTab] = useState<ManagerRecipeTab>('paths');
  const [overview, setOverview] = useState<ExecutiveOverviewResponse | null>(null);
  const [overviewLoading, setOverviewLoading] = useState(false);
  const [overviewError, setOverviewError] = useState<string | null>(null);
  const [overviewTick, setOverviewTick] = useState(0);
  const [planDraft, setPlanDraft] = useState<PlanDraftStatusResponse | null>(null);
  const [planDraftTick, setPlanDraftTick] = useState(0);
  const [draftBannerDismissed, setDraftBannerDismissed] = useState(false);
  const [draftBusy, setDraftBusy] = useState(false);
  const [draftError, setDraftError] = useState<string | null>(null);
  const [reviewMode, setReviewMode] = useState(false);
  const [graphDiff, setGraphDiff] = useState<ArchitectureDiffReport | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);
  const [diffError, setDiffError] = useState<string | null>(null);
  const [diffTick, setDiffTick] = useState(0);
  const [canvasConnectionMode, setCanvasConnectionMode] = useState<
    'require_relation' | 'forbid_relation'
  >('require_relation');
  const [lastVerification, setLastVerification] = useState<VerificationReport | null>(null);
  const [liveVerifyBanner, setLiveVerifyBanner] = useState<{
    passed: boolean;
    governancePassed: boolean;
    semanticPassed: boolean;
    behavioralPassed: boolean;
    shaclViolationCount: number;
    unsatisfiedPlanCount: number;
  } | null>(null);
  const [lastWsEventName, setLastWsEventName] = useState<string | null>(null);
  const [selectedNode, setSelectedNode] = useState<HierarchyNode | null>(null);
  const [selectedEdge, setSelectedEdge] = useState<HierarchyEdge | null>(null);
  const [neighborhood, setNeighborhood] = useState<NeighborhoodResponse | null>(null);
  const [neighborhoodHops, setNeighborhoodHops] = useState(1);
  const [neighborhoodLoading, setNeighborhoodLoading] = useState(false);
  const [neighborhoodError, setNeighborhoodError] = useState<string | null>(null);
  const [highlightedIris, setHighlightedIris] = useState<Set<string>>(() => new Set());
  const [pathHighlightedIris, setPathHighlightedIris] = useState<Set<string>>(() => new Set());

  const effectiveHighlightedIris = useMemo(() => {
    const merged = new Set<string>(pathHighlightedIris);
    if (mode !== 'explorer') {
      for (const iri of highlightedIris) {
        merged.add(iri);
      }
    }
    return merged;
  }, [mode, highlightedIris, pathHighlightedIris]);

  const effectiveLens: HierarchyLens = mode === 'explorer' ? 'domain' : lens;
  const effectiveIncludeNeighbors = mode === 'explorer' ? showNeighbors : true;
  const effectiveAutoUnwrap =
    mode === 'explorer' && nav.level === 1 && nav.conceptStack.length === 0;

  const selectedNodeId = selectedNode?.id ?? null;
  const selectedNodeKind = selectedNode?.kind ?? null;
  selectedNodeIdRef.current = selectedNodeId;

  const planRef = useRef<ReconciliationPlanReport | null>(plan);
  planRef.current = plan;
  const highlightedIrisRef = useRef<Set<string>>(effectiveHighlightedIris);
  highlightedIrisRef.current = effectiveHighlightedIris;
  const activeDiffRef = useRef<ArchitectureDiffReport | null>(null);
  activeDiffRef.current = reviewMode ? graphDiff : null;

  const activeParent = useMemo(() => {
    if (nav.level === 1 && nav.conceptStack.length > 0) {
      return nav.conceptStack[nav.conceptStack.length - 1]!.id;
    }
    if (nav.level === 2) {
      return nav.l1Parent?.id;
    }
    if (nav.level === 3) {
      return nav.l2Parent?.id;
    }
    return undefined;
  }, [nav]);

  const navScopeKey = useMemo(
    () =>
      JSON.stringify({
        canvasView,
        level: nav.level,
        conceptStack: nav.conceptStack.map((c) => c.id),
        l1Parent: nav.l1Parent?.id ?? '',
        l2Parent: nav.l2Parent?.id ?? '',
        focusEntity: nav.focusEntity?.id ?? '',
        lens: effectiveLens,
        flowTargetId: flowTarget?.id ?? '',
        flowDirection,
        flowDepth,
        mode,
      }),
    [canvasView, nav, effectiveLens, flowTarget?.id, flowDirection, flowDepth, mode],
  );
  const navScopeKeyRef = useRef(navScopeKey);
  navScopeKeyRef.current = navScopeKey;

  const handleSetMode = useCallback((nextMode: StudioMode) => {
    setMode(nextMode);
    persistStudioMode(nextMode);
    if (nextMode === 'explorer') {
      setHighlightedIris(new Set());
    }
    setActiveDrawer((curr) => {
      if (nextMode === 'explorer' && (curr === 'plan' || curr === 'shapes' || curr === 'sparql')) {
        return 'none';
      }
      if (nextMode === 'architect' && curr === 'composer') {
        return 'none';
      }
      return curr;
    });
  }, []);

  useEffect(() => {
    if (bootstrappedRef.current) {
      return;
    }
    bootstrappedRef.current = true;

    if (isStaticPortalMode()) {
      const snap = getStaticSnapshot();
      setStaticMode(true);
      setSession({ authenticated: true, worktree: snap?.repo_name });
      setAuthState('authenticated');
      setAuthError(null);
      return;
    }

    async function bootstrap() {
      try {
        const status = initialLaunchToken
          ? await studioApi.createSession(initialLaunchToken)
          : await studioApi.getSession();
        if (status.authenticated) {
          setSession(status);
          setAuthState('authenticated');
          setAuthError(null);
        } else {
          setAuthState('unauthenticated');
        }
      } catch (err) {
        if (err instanceof ApiError && err.status === 401) {
          setAuthState('unauthenticated');
          if (initialLaunchToken) {
            setAuthError('Invalid daemon launch token.');
          }
        } else {
          if (!initialLaunchToken) {
            const loaded = await tryLoadStaticSnapshotFromHttp();
            if (loaded) {
              setStaticMode(true);
              setMode('explorer');
              setActiveDrawer('overview');
              setSession({ authenticated: true, worktree: loaded.repo_name });
              setAuthState('authenticated');
              setAuthError(null);
              return;
            }
          }
          setAuthState('unauthenticated');
          setAuthError(err instanceof Error ? err.message : 'Failed to connect to daemon');
        }
      }
    }

    void bootstrap();
  }, [initialLaunchToken]);

  useEffect(() => {
    if (authState !== 'authenticated' || staticMode) {
      setWsConnected(false);
      return;
    }
    const BACKOFF_MS = [500, 1000, 2000, 5000];

    let closedByEffect = false;
    let ws: WebSocket | null = null;
    let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
    let attempt = 0;

    const resolveRelocatedModule = (
      modId: string,
      relocated: Record<string, string>,
    ): string | undefined => {
      if (relocated[modId]) {
        return relocated[modId];
      }
      const prefix = `${modId}#`;
      for (const [oldIri, newIri] of Object.entries(relocated)) {
        if (oldIri.startsWith(prefix)) {
          const [newMod] = newIri.split('#');
          if (newMod && newMod !== modId) {
            return newMod;
          }
        }
      }
      return undefined;
    };

    const connect = () => {
      if (closedByEffect) {
        return;
      }
      const currentWs = new WebSocket(buildEventsWebSocketUrl());
      ws = currentWs;

      currentWs.onopen = () => {
        if (closedByEffect || ws !== currentWs) {
          currentWs.close();
          return;
        }
        attempt = 0;
        setWsConnected(true);
      };

      currentWs.onerror = () => {
        if (!closedByEffect && ws === currentWs) {
          setWsConnected(false);
        }
      };

      currentWs.onclose = () => {
        if (closedByEffect || ws !== currentWs) {
          return;
        }
        setWsConnected(false);
        if (reconnectTimer === null) {
          const delay = BACKOFF_MS[Math.min(attempt, BACKOFF_MS.length - 1)] ?? 5000;
          attempt += 1;
          reconnectTimer = setTimeout(() => {
            reconnectTimer = null;
            connect();
          }, delay);
        }
      };

      currentWs.onmessage = (msg) => {
        try {
          const ev = JSON.parse(String(msg.data)) as ControlPlaneEvent;
          setLastWsEventName(ev.event);

          if (ev.event === 'bindings_relocated') {
            const relocated = ev.payload?.relocated_entities as Record<string, string> | undefined;
            if (relocated) {
              setSelectedNode((prev) =>
                prev && relocated[prev.id] ? { ...prev, id: relocated[prev.id] } : prev,
              );
              setNav((prev) => {
                let next = prev;
                if (prev.l2Parent) {
                  const newModIri = resolveRelocatedModule(prev.l2Parent.id, relocated);
                  if (newModIri && newModIri !== prev.l2Parent.id) {
                    next = {
                      ...next,
                      l2Parent: {
                        id: newModIri,
                        label: newModIri.replace(/^urn:grafr:entity:/, ''),
                      },
                    };
                  }
                }
                if (prev.focusEntity && relocated[prev.focusEntity.id]) {
                  const newFocusId = relocated[prev.focusEntity.id]!;
                  next = {
                    ...next,
                    focusEntity: {
                      ...prev.focusEntity,
                      id: newFocusId,
                    },
                  };
                }
                return next;
              });
            }
          }

          if (ev.event === 'enrichment_progress') {
            setEnrichProgress(ev.payload as unknown as EnrichJobStatus);
            return;
          }

          if (ev.event === 'enrichment_failed') {
            setEnrichProgress((prev) => ({
              running: false,
              job_id: prev?.job_id,
              provider: prev?.provider,
              model: prev?.model,
              phase: 'failed',
              current_batch: prev?.current_batch ?? 0,
              total_batches: prev?.total_batches ?? 0,
              entities_count: prev?.entities_count ?? 0,
              bindings_written_so_far: prev?.bindings_written_so_far ?? 0,
              error: String(ev.payload?.error ?? 'Background enrichment failed'),
            }));
            return;
          }

          if (ev.event === 'semantic_updated') {
            setEnrichProgress((prev) =>
              prev?.running ? { ...prev, running: false, phase: 'completed' } : prev,
            );
          }

          if (ev.event === 'verification_completed') {
            const p = ev.payload ?? {};
            setLiveVerifyBanner({
              passed: Boolean(p.passed),
              governancePassed: Boolean(p.governance_passed),
              semanticPassed: Boolean(p.semantic_passed),
              behavioralPassed: Boolean(p.behavioral_passed),
              shaclViolationCount: Number(p.shacl_violation_count ?? 0),
              unsatisfiedPlanCount: Number(p.unsatisfied_plan_count ?? 0),
            });
          }

          if (ev.event === 'plan_draft_updated') {
            setDraftBannerDismissed(false);
            setPlanDraftTick((t) => t + 1);
            if (ev.payload?.has_draft === false) {
              setPlanDraft(null);
            }
            return;
          }

          if (
            ev.event === 'index_updated' ||
            ev.event === 'bindings_relocated' ||
            ev.event === 'drift_detected' ||
            ev.event === 'graph_updated'
          ) {
            scheduleRefresh({ graph: true });
            setDiffTick((t) => t + 1);
          } else if (ev.event === 'plan_updated' || ev.event === 'semantic_updated') {
            scheduleRefresh({ graph: true, plan: true });
            setDiffTick((t) => t + 1);
          } else if (ev.event === 'shapes_updated') {
            scheduleRefresh({ graph: true, shapes: true });
          } else if (
            ev.event === 'verification_completed' ||
            ev.event === 'resync_required'
          ) {
            scheduleRefresh({ graph: true, plan: true, shapes: true });
            setDiffTick((t) => t + 1);
          }
        } catch {
          scheduleRefresh({ graph: true, plan: true, shapes: true });
        }
      };
    };

    void connect();

    return () => {
      closedByEffect = true;
      setWsConnected(false);
      if (reconnectTimer !== null) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      if (ws) {
        ws.onopen = null;
        ws.onmessage = null;
        ws.onerror = null;
        ws.onclose = null;
        ws.close();
        ws = null;
      }
    };
  }, [authState, staticMode, scheduleRefresh]);

  const handleDrillDown = useCallback(
    (node: HierarchyNode) => {
      const targetParent = node.drilldown_parent ?? node.id;
      const nodeLabel = mode === 'explorer' ? displayNodeName(node) : node.label;
      setSelectedNode(null);
      setSelectedEdge(null);
      setNeighborhood(null);
      setCanvasView('hierarchy');
      setNav((prev) => {
        if (prev.level === 1 && node.has_child_concepts) {
          const alreadyTop =
            prev.conceptStack.length > 0 &&
            prev.conceptStack[prev.conceptStack.length - 1]!.id === targetParent;
          return {
            level: 1,
            conceptStack: alreadyTop
              ? prev.conceptStack
              : [...prev.conceptStack, { id: targetParent, label: nodeLabel }],
          };
        }
        if (prev.level === 1) {
          return {
            level: 2,
            conceptStack: prev.conceptStack,
            l1Parent: { id: targetParent, label: nodeLabel },
          };
        }
        if (prev.level === 2) {
          return {
            level: 3,
            conceptStack: prev.conceptStack,
            l1Parent: prev.l1Parent,
            l2Parent: { id: targetParent, label: nodeLabel },
          };
        }
        return prev;
      });
    },
    [mode],
  );

  const handleInspect = useCallback((node: HierarchyNode) => {
    setSelectedEdge(null);
    setSelectedNode(node);
    setActiveDrawer((curr) => (curr === 'overview' || curr === 'recipes' ? 'none' : curr));
  }, []);

  const onDrillDownRef = useRef(handleDrillDown);
  onDrillDownRef.current = handleDrillDown;
  const onInspectRef = useRef(handleInspect);
  onInspectRef.current = handleInspect;
  const stableDrillDown = useCallback((node: HierarchyNode) => {
    onDrillDownRef.current(node);
  }, []);
  const stableInspect = useCallback((node: HierarchyNode) => {
    onInspectRef.current(node);
  }, []);

  const handleSearchSelect = useCallback((item: SearchResultItem) => {
    setCanvasView('hierarchy');
    setSelectedEdge(null);
    setNeighborhood(null);
    setNav(() => {
      if (item.navigation_level === 1) {
        return {
          level: 1,
          conceptStack: item.parent_concept_iri
            ? [
                {
                  id: item.parent_concept_iri,
                  label: item.parent_concept_label ?? item.parent_concept_iri,
                },
              ]
            : [],
        };
      }
      if (item.navigation_level === 2) {
        return {
          level: 2,
          conceptStack: [],
          l1Parent: item.parent_concept_iri
            ? {
                id: item.parent_concept_iri,
                label: item.parent_concept_label ?? item.parent_concept_iri,
              }
            : undefined,
        };
      }
      return {
        level: 3,
        conceptStack: [],
        l1Parent: item.parent_concept_iri
          ? {
              id: item.parent_concept_iri,
              label: item.parent_concept_label ?? item.parent_concept_iri,
            }
          : undefined,
        l2Parent: item.parent_module_iri
          ? {
              id: item.parent_module_iri,
              label: item.parent_module_label ?? item.parent_module_iri,
            }
          : undefined,
        focusEntity: { id: item.id, label: item.display_name },
      };
    });
    const syntheticNode: HierarchyNode = {
      id: item.id,
      kind: item.kind,
      entity_kind: item.entity_kind,
      label: item.label,
      display_name: item.display_name,
      summary: item.summary,
      summary_source: item.summary_source,
      repo_path: item.repo_path,
      in_parent_scope: true,
      member_module_count: 0,
      member_entity_count: 0,
      badges: item.badges,
    };
    setSelectedNode(syntheticNode);
  }, []);

  const handleSelectNodeByIri = useCallback(
    (target: {
      id: string;
      label: string;
      kind: string;
      summary?: string;
      repo_path?: string;
    }) => {
      const existing =
        hierarchy?.nodes.find((n) => n.id === target.id) ??
        flowData?.nodes.find((n) => n.id === target.id);
      if (existing) {
        setSelectedEdge(null);
        setSelectedNode(existing);
        return;
      }
      setSelectedEdge(null);
      setSelectedNode({
        id: target.id,
        kind: target.kind,
        label: target.label,
        display_name: target.label,
        summary: target.summary,
        repo_path: target.repo_path,
        in_parent_scope: true,
        member_module_count: 0,
        member_entity_count: 0,
        badges: [],
      });
    },
    [hierarchy, flowData],
  );

  const handleOpenFlowCanvas = useCallback((target: { id: string; label: string }) => {
    setFlowTarget((prev) => {
      if (prev?.id !== target.id) {
        setFlowData(null);
      }
      return target;
    });
    setCanvasView('flow');
    setSelectedEdge(null);
  }, []);

  const handlePlanMutate = useCallback(
    async (req: PlanMutateRequest) => {
      const res = await studioApi.mutatePlan(req);
      setPlan(res.plan);
      scheduleRefresh({ graph: true, plan: true });
    },
    [scheduleRefresh],
  );

  const handleRunVerify = useCallback(
    async (allowGovernanceEdits: boolean, verifyMode?: VerificationMode) => {
      const report = await studioApi.runVerification({
        allow_governance_edits: allowGovernanceEdits,
        include_heuristic: includeHeuristic,
        mode: verifyMode,
      });
      setLastVerification(report);
      setLiveVerifyBanner({
        passed: report.passed,
        governancePassed: report.governance.passed,
        semanticPassed: report.semantic_gate.passed,
        behavioralPassed: report.behavioral_gate.passed,
        shaclViolationCount: report.semantic_gate.violations.length,
        unsatisfiedPlanCount: report.semantic_gate.unsatisfied_plan_operations.length,
      });
      scheduleRefresh({ graph: true, plan: true, shapes: true });
      setDiffTick((t) => t + 1);
    },
    [includeHeuristic, scheduleRefresh],
  );

  const handleApproveDraft = useCallback(
    async (replaceActive: boolean) => {
      setDraftBusy(true);
      setDraftError(null);
      try {
        const res = await studioApi.approvePlanDraft(replaceActive);
        setPlan(res.plan);
        setPlanDraft(null);
        setDraftBannerDismissed(false);
        setPlanDraftTick((t) => t + 1);
        scheduleRefresh({ graph: true, plan: true });
      } catch (err) {
        setDraftError(err instanceof Error ? err.message : 'Failed to approve Change Plan draft');
      } finally {
        setDraftBusy(false);
      }
    },
    [scheduleRefresh],
  );

  const handleDiscardDraft = useCallback(async () => {
    setDraftBusy(true);
    setDraftError(null);
    try {
      await studioApi.discardPlanDraft();
      setPlanDraft(null);
      setPlanDraftTick((t) => t + 1);
    } catch (err) {
      setDraftError(err instanceof Error ? err.message : 'Failed to discard Change Plan draft');
    } finally {
      setDraftBusy(false);
    }
  }, []);

  const handleSimulateDraft = useCallback(async () => {
    setDraftBusy(true);
    setDraftError(null);
    try {
      const sim = await studioApi.simulatePlan({
        source: 'draft',
        include_heuristic: includeHeuristic,
      });
      setPlanDraft((prev) => (prev ? { ...prev, simulation: sim } : prev));
    } catch (err) {
      setDraftError(err instanceof Error ? err.message : 'Failed to simulate Change Plan draft');
    } finally {
      setDraftBusy(false);
    }
  }, [includeHeuristic]);

  const handleToggleReviewMode = useCallback(() => {
    setReviewMode((prev) => {
      const next = !prev;
      setActiveDrawer((curr) => (next ? 'review' : curr === 'review' ? 'none' : curr));
      return next;
    });
  }, []);

  const runWithErrorBanner = useCallback(
    async (action: () => Promise<unknown>, fallbackMessage: string) => {
      setErrorMessage(null);
      try {
        await action();
      } catch (err) {
        setErrorMessage(err instanceof Error ? err.message : fallbackMessage);
      }
    },
    [],
  );

  const handleCanvasConnect = useCallback(
    (conn: Connection) => {
      if (mode !== 'architect') {
        return;
      }
      if (!conn.source || !conn.target || conn.source === conn.target) {
        return;
      }
      void runWithErrorBanner(
        () =>
          handlePlanMutate({
            action: canvasConnectionMode,
            source: conn.source!,
            target: conn.target!,
            relation_kind: 'dependsOn',
          }),
        'Failed to mutate Change Plan from canvas connection',
      );
    },
    [mode, canvasConnectionMode, handlePlanMutate, runWithErrorBanner],
  );

  const handleCanvasInit = useCallback(
    (instance: ReactFlowInstance<Node<C4NodeData, 'c4Node'>, Edge<C4EdgeData>>) => {
      rfInstanceRef.current = instance;
    },
    [],
  );

  const handleCanvasNodeClick = useCallback(
    (_e: React.MouseEvent, node: Node<C4NodeData, 'c4Node'>) => {
      handleInspect(node.data.node);
    },
    [handleInspect],
  );

  const handleCanvasEdgeClick = useCallback(
    (_e: React.MouseEvent, edge: Edge<C4EdgeData>) => {
      if (edge.data?.edge) {
        setSelectedNode(null);
        setSelectedEdge(edge.data.edge);
      }
    },
    [],
  );

  const handleEnrichSemantics = useCallback(
    async (req: SemanticEnrichRequest) => {
      const result = await studioApi.startOrRunEnrichment({
        ...req,
        async_job: !req.dry_run ? true : undefined,
      });
      if (result.kind === 'async') {
        setEnrichProgress(result.job);
        return null;
      }
      if (!req.dry_run) {
        scheduleRefresh({ graph: true, plan: true });
      }
      return result.report;
    },
    [scheduleRefresh],
  );

  const handleCurateSemantics = useCallback(
    async (req: SemanticCurateRequest) => {
      const res = await studioApi.curateSemantics(req);
      scheduleRefresh({ graph: true, plan: true });
      return res;
    },
    [scheduleRefresh],
  );

  const handleInstallShapeTemplate = useCallback(
    async (req: InstallShapeTemplateRequest) => {
      await studioApi.installShapeTemplate(req);
      scheduleRefresh({ graph: true, shapes: true, plan: true });
    },
    [scheduleRefresh],
  );

  const handleExecuteSparql = useCallback(
    async (params: { query: string; confirm_update: boolean }) => {
      const res = await studioApi.executeSparql(params);
      setHighlightedIris(new Set(res.matched_iris ?? []));
      if (res.kind === 'update') {
        scheduleRefresh({ graph: true, plan: true, shapes: true });
      }
      return res;
    },
    [scheduleRefresh],
  );

  // Load hierarchy slice whenever navigation, lens, filters, or live refresh changes (with client cache)
  useEffect(() => {
    if (authState !== 'authenticated') {
      return;
    }
    if (lastGraphTickForCacheRef.current !== graphTick) {
      hierarchyCacheRef.current.clear();
      lastGraphTickForCacheRef.current = graphTick;
    }

    const focusParam = nav.level === 3 ? nav.focusEntity?.id : undefined;
    const cacheKey = JSON.stringify({
      level: nav.level,
      lens: effectiveLens,
      parent: activeParent ?? '',
      focus: focusParam ?? '',
      include_heuristic: includeHeuristic,
      include_utilities: includeUtilities,
      include_tests: includeTests,
      include_neighbors: effectiveIncludeNeighbors,
      auto_unwrap_single_root: effectiveAutoUnwrap,
    });
    const cached = hierarchyCacheRef.current.get(cacheKey);
    if (cached) {
      setHierarchy(cached);
      setGraphError(null);
      setHierarchyLoading(false);
      return;
    }

    const controller = new AbortController();
    setHierarchyLoading(true);

    async function loadHierarchy() {
      try {
        const hierRes = await studioApi.getHierarchy(
          {
            level: nav.level,
            lens: effectiveLens,
            parent: activeParent,
            focus: focusParam,
            include_heuristic: includeHeuristic,
            include_utilities: includeUtilities,
            include_tests: includeTests,
            include_neighbors: effectiveIncludeNeighbors,
            auto_unwrap_single_root: effectiveAutoUnwrap,
          },
          controller.signal,
        );
        if (controller.signal.aborted) return;
        hierarchyCacheRef.current.set(cacheKey, hierRes);
        setHierarchy(hierRes);
        setGraphError(null);
        setHierarchyLoading(false);
      } catch (err) {
        if (!controller.signal.aborted && !isAbortError(err)) {
          setGraphError(err instanceof Error ? err.message : 'Failed to load hierarchy');
          setHierarchyLoading(false);
        }
      }
    }

    void loadHierarchy();
    return () => {
      controller.abort();
    };
  }, [
    authState,
    nav.level,
    activeParent,
    nav.focusEntity?.id,
    effectiveLens,
    includeHeuristic,
    includeUtilities,
    includeTests,
    effectiveIncludeNeighbors,
    effectiveAutoUnwrap,
    graphTick,
  ]);

  // Load Change Plan independently so navigation clicks never block on it
  useEffect(() => {
    if (authState !== 'authenticated') {
      return;
    }
    const controller = new AbortController();

    async function loadPlan() {
      try {
        const planRes = await studioApi.getPlan(includeHeuristic, controller.signal);
        if (controller.signal.aborted) return;
        setPlan(planRes);
      } catch (err) {
        if (controller.signal.aborted || isAbortError(err)) return;
        // Keep last loaded plan on transient errors
      }
    }

    void loadPlan();
    return () => {
      controller.abort();
    };
  }, [authState, includeHeuristic, planTick]);

  // Load SHACL shapes only in Architect mode or when the shapes drawer is opened
  useEffect(() => {
    if (authState !== 'authenticated') {
      return;
    }
    if (mode !== 'architect' && activeDrawer !== 'shapes') {
      return;
    }
    const controller = new AbortController();

    async function loadShapes() {
      try {
        const shapesRes = await studioApi.getShapes(controller.signal);
        if (controller.signal.aborted) return;
        setShapes(shapesRes);
      } catch (err) {
        if (controller.signal.aborted || isAbortError(err)) return;
        // Keep last loaded shapes on transient errors
      }
    }

    void loadShapes();
    return () => {
      controller.abort();
    };
  }, [authState, mode, activeDrawer, shapesTick]);

  // Fetch Flow Graph when Flow Canvas View is active
  const flowTargetId = flowTarget?.id ?? null;
  useEffect(() => {
    if (authState !== 'authenticated' || canvasView !== 'flow' || !flowTargetId) {
      setFlowLoading(false);
      return;
    }
    const controller = new AbortController();
    setFlowLoading(true);

    async function loadFlow() {
      if (!flowTargetId) return;
      try {
        const res = await studioApi.getFlow(
          {
            iri: flowTargetId,
            direction: flowDirection,
            depth: flowDepth,
            include_heuristic: includeHeuristic,
          },
          controller.signal,
        );
        if (controller.signal.aborted) return;
        setFlowData(res);
        setFlowError(null);
        setFlowLoading(false);
      } catch (err) {
        if (!controller.signal.aborted && !isAbortError(err)) {
          setFlowError(err instanceof Error ? err.message : 'Failed to load flow map');
          setFlowLoading(false);
        }
      }
    }

    void loadFlow();
    return () => {
      controller.abort();
    };
  }, [authState, canvasView, flowTargetId, flowDirection, flowDepth, includeHeuristic, graphTick]);

  // Run deterministic ELK layered layout ONLY when active graph data or mode changes
  useEffect(() => {
    if (canvasView === 'flow') {
      if (!flowData) {
        return;
      }
      let cancelled = false;
      setLayoutLoading(true);

      async function runFlowLayout() {
        if (!flowData) return;
        try {
          const result = await computeDeterministicFlowLayout({
            nodes: flowData.nodes,
            edges: flowData.edges,
            focalIri: flowData.focal_iri,
            mode,
            serverTruncated: flowData.truncated,
            serverHiddenNodes: flowData.hidden_node_count,
            serverHiddenEdges: flowData.hidden_edge_count,
            plan: planRef.current,
            selectedNodeId: selectedNodeIdRef.current,
            onDrillDown: stableDrillDown,
            onInspect: stableInspect,
          });
          if (cancelled) return;
          laidOutEdgesRef.current = { view: 'flow', edges: result.cappedEdges };
          const withHighlights = applySparqlHighlightsToNodes(
            result.nodes,
            EMPTY_HIGHLIGHTED_IRIS,
            3,
          );
          setRfNodes(
            withHighlights.map((n) => {
              const diffStatus = computeNodeDiffStatus(n.data.node, activeDiffRef.current);
              return diffStatus === n.data.node.diff_status
                ? n
                : { ...n, data: { ...n.data, node: { ...n.data.node, diff_status: diffStatus } } };
            }),
          );
          setRfEdges(decorateFlowEdges(result.cappedEdges as FlowEdge[], planRef.current, mode));
          setLayoutMeta({
            truncated: result.truncated,
            hiddenNodeCount: result.hiddenNodeCount,
            hiddenEdgeCount: result.hiddenEdgeCount,
          });
          setLayoutLoading(false);
          const scopeKey = navScopeKeyRef.current;
          if (lastFitScopeKeyRef.current !== scopeKey) {
            lastFitScopeKeyRef.current = scopeKey;
            setFitViewVersion((v) => v + 1);
          }
        } catch (err) {
          if (!cancelled) {
            setLayoutLoading(false);
            setErrorMessage(err instanceof Error ? err.message : 'Failed to compute flow layout');
          }
        }
      }

      void runFlowLayout();
      return () => {
        cancelled = true;
      };
    }

    if (!hierarchy) {
      return;
    }
    let cancelled = false;
    setLayoutLoading(true);

    async function runLayout() {
      if (!hierarchy) return;
      try {
        const result = await computeDeterministicC4Layout({
          level: hierarchy.level,
          mode,
          nodes: hierarchy.nodes,
          edges: hierarchy.edges,
          serverTruncated: hierarchy.truncated,
          serverHiddenNodes: hierarchy.hidden_node_count,
          serverHiddenEdges: hierarchy.hidden_edge_count,
          plan: planRef.current,
          highlightedIris: highlightedIrisRef.current,
          selectedNodeId: selectedNodeIdRef.current,
          onDrillDown: stableDrillDown,
          onInspect: stableInspect,
        });
        if (cancelled) return;
        laidOutEdgesRef.current = { view: 'hierarchy', edges: result.cappedEdges };
        const withHighlights = applySparqlHighlightsToNodes(
          result.nodes,
          highlightedIrisRef.current,
          hierarchy.level,
        );
        setRfNodes(
          withHighlights.map((n) => {
            const diffStatus = computeNodeDiffStatus(n.data.node, activeDiffRef.current);
            return diffStatus === n.data.node.diff_status
              ? n
              : { ...n, data: { ...n.data, node: { ...n.data.node, diff_status: diffStatus } } };
          }),
        );
        setRfEdges(decorateC4Edges(result.cappedEdges, planRef.current, mode));
        setLayoutMeta({
          truncated: result.truncated,
          hiddenNodeCount: result.hiddenNodeCount,
          hiddenEdgeCount: result.hiddenEdgeCount,
        });
        setLayoutLoading(false);
        const scopeKey = navScopeKeyRef.current;
        if (lastFitScopeKeyRef.current !== scopeKey) {
          lastFitScopeKeyRef.current = scopeKey;
          setFitViewVersion((v) => v + 1);
        }
      } catch (err) {
        if (!cancelled) {
          setLayoutLoading(false);
          setErrorMessage(err instanceof Error ? err.message : 'Failed to compute graph layout');
        }
      }
    }

    void runLayout();
    return () => {
      cancelled = true;
    };
  }, [canvasView, flowData, hierarchy, mode]);

  // Synchronously patch SPARQL / Path Finder highlight flags without re-running ELK layout or fitView
  useEffect(() => {
    const level: C4Level = hierarchy?.level ?? 1;
    const iris = canvasView === 'flow' ? EMPTY_HIGHLIGHTED_IRIS : effectiveHighlightedIris;
    setRfNodes((prev) => applySparqlHighlightsToNodes(prev, iris, level));
  }, [effectiveHighlightedIris, canvasView, hierarchy?.level]);

  // Load Executive System Overview & Manager Recipes inventory lazily when drawer opens
  useEffect(() => {
    if (
      authState !== 'authenticated' ||
      (activeDrawer !== 'overview' && activeDrawer !== 'recipes')
    ) {
      return;
    }
    const controller = new AbortController();
    setOverviewLoading(true);
    setOverviewError(null);

    studioApi
      .fetchGraphOverview(controller.signal)
      .then((res) => {
        if (!controller.signal.aborted) {
          setOverview(res);
          setOverviewLoading(false);
        }
      })
      .catch((err) => {
        if (!controller.signal.aborted && !isAbortError(err)) {
          setOverviewError(err instanceof Error ? err.message : 'Failed to load system overview');
          setOverviewLoading(false);
        }
      });

    return () => {
      controller.abort();
    };
  }, [authState, activeDrawer, graphTick, overviewTick]);

  // Synchronously re-decorate edges when Change Plan updates without re-running ELK layout or fitView
  useEffect(() => {
    const laidOut = laidOutEdgesRef.current;
    if (!laidOut || laidOut.view !== canvasView) {
      return;
    }
    if (laidOut.view === 'flow') {
      setRfEdges(decorateFlowEdges(laidOut.edges as FlowEdge[], plan, mode));
    } else {
      setRfEdges(decorateC4Edges(laidOut.edges, plan, mode));
    }
  }, [plan, mode, canvasView]);

  // Load pending AI Change Plan draft whenever authenticated or notified via WS
  useEffect(() => {
    if (authState !== 'authenticated' || staticMode) {
      return;
    }
    const controller = new AbortController();

    async function loadPlanDraft() {
      try {
        const draftRes = await studioApi.fetchPlanDraft(includeHeuristic, controller.signal);
        if (controller.signal.aborted) return;
        setPlanDraft(draftRes.has_draft ? draftRes : null);
      } catch {
        // Older mocks or unavailable draft endpoint: treat as no draft
      }
    }

    void loadPlanDraft();
    return () => {
      controller.abort();
    };
  }, [authState, staticMode, includeHeuristic, planDraftTick]);

  // Load HEAD architectural diff when Review Changes vs. HEAD mode is active
  useEffect(() => {
    if (authState !== 'authenticated' || !reviewMode || staticMode) {
      return;
    }
    const controller = new AbortController();
    setDiffLoading(true);
    setDiffError(null);

    studioApi
      .fetchGraphDiff(
        { baseline: 'HEAD', include_heuristic: includeHeuristic },
        controller.signal,
      )
      .then((res) => {
        if (!controller.signal.aborted) {
          setGraphDiff(res);
          setDiffLoading(false);
        }
      })
      .catch((err) => {
        if (!controller.signal.aborted && !isAbortError(err)) {
          setDiffError(err instanceof Error ? err.message : 'Failed to load architectural diff');
          setDiffLoading(false);
        }
      });

    return () => {
      controller.abort();
    };
  }, [authState, reviewMode, includeHeuristic, diffTick]);

  // Synchronously patch diff overlay badges onto laid-out nodes without re-running ELK layout
  useEffect(() => {
    const activeDiff = reviewMode ? graphDiff : null;
    setRfNodes((prev) => {
      let changed = false;
      const next = prev.map((n) => {
        const nextStatus = computeNodeDiffStatus(n.data.node, activeDiff);
        if (n.data.node.diff_status === nextStatus) {
          return n;
        }
        changed = true;
        return {
          ...n,
          data: {
            ...n.data,
            node: {
              ...n.data.node,
              diff_status: nextStatus,
            },
          },
        };
      });
      return changed ? next : prev;
    });
  }, [reviewMode, graphDiff, hierarchy, flowData]);

  // Synchronously update selection highlight without re-running ELK layout
  useEffect(() => {
    setRfNodes((prev) => {
      let changed = false;
      const next = prev.map((n) => {
        const isSel = n.id === selectedNodeId;
        if (n.data.selected === isSel) {
          return n;
        }
        changed = true;
        return { ...n, data: { ...n.data, selected: isSel } };
      });
      return changed ? next : prev;
    });
  }, [selectedNodeId]);

  // Re-fit viewport ONLY when navigation scope changed
  useEffect(() => {
    if (fitViewVersion === 0) {
      return;
    }
    const raf = window.requestAnimationFrame(() => {
      void rfInstanceRef.current?.fitView({ padding: 0.16, maxZoom: 1.05, duration: 220 });
    });
    return () => window.cancelAnimationFrame(raf);
  }, [fitViewVersion]);

  // Fetch 1-2 hop neighborhood when a concrete node is inspected (stabilized on id + kind)
  useEffect(() => {
    if (authState !== 'authenticated' || !selectedNodeId || !selectedNodeKind) {
      setNeighborhood(null);
      setNeighborhoodError(null);
      return;
    }
    if (
      selectedNodeKind === 'planned_entity' ||
      selectedNodeKind === 'planned_module' ||
      selectedNodeId.startsWith('urn:grafr:cluster:')
    ) {
      setNeighborhood(null);
      setNeighborhoodError(null);
      return;
    }

    const controller = new AbortController();
    setNeighborhoodLoading(true);
    setNeighborhoodError(null);

    studioApi
      .getNeighborhood(
        {
          iri: selectedNodeId,
          hops: neighborhoodHops,
          include_heuristic: includeHeuristic,
        },
        controller.signal,
      )
      .then((res) => {
        if (!controller.signal.aborted) {
          setNeighborhood(res);
          setNeighborhoodLoading(false);
        }
      })
      .catch((err) => {
        if (!controller.signal.aborted && !isAbortError(err)) {
          setNeighborhoodError(
            err instanceof Error ? err.message : 'Failed to load neighborhood',
          );
          setNeighborhoodLoading(false);
        }
      });

    return () => {
      controller.abort();
    };
  }, [authState, selectedNodeId, selectedNodeKind, neighborhoodHops, includeHeuristic, graphTick]);

  async function handleManualSignIn(e: React.FormEvent) {
    e.preventDefault();
    const trimmed = manualToken.trim();
    if (!trimmed) {
      return;
    }
    try {
      const status = await studioApi.createSession(trimmed);
      setSession(status);
      setAuthState('authenticated');
      setAuthError(null);
      setErrorMessage(null);
      setManualToken('');
    } catch (err) {
      setAuthError(err instanceof Error ? err.message : 'Authentication failed');
    }
  }

  async function handleSignOut() {
    try {
      await studioApi.deleteSession();
      setSession(null);
      hierarchyCacheRef.current.clear();
      laidOutEdgesRef.current = null;
      lastFitScopeKeyRef.current = null;
      setHierarchy(null);
      setFlowData(null);
      setCanvasView('hierarchy');
      setFlowTarget(null);
      setPlan(null);
      setShapes(null);
      setRfNodes([]);
      setRfEdges([]);
      setSelectedNode(null);
      setSelectedEdge(null);
      setNeighborhood(null);
      setLiveVerifyBanner(null);
      setLastVerification(null);
      setPlanDraft(null);
      setGraphDiff(null);
      setReviewMode(false);
      setHighlightedIris(new Set());
      setActiveDrawer('none');
      setErrorMessage(null);
      setAuthError(null);
      setAuthState('unauthenticated');
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        setSession(null);
        setAuthState('unauthenticated');
      } else {
        setErrorMessage(err instanceof Error ? err.message : 'Failed to sign out');
      }
    }
  }

  if (authState === 'bootstrapping') {
    return (
      <div className="studio-auth-screen" data-testid="studio-bootstrapping">
        Connecting to Grafr worktree daemon…
      </div>
    );
  }

  if (authState === 'unauthenticated') {
    return (
      <div className="studio-auth-screen" data-testid="studio-unauthenticated">
        <h1>Grafr Visual Graph Studio</h1>
        <p>
          Launch via <code>grafr serve</code> or enter your worktree daemon token:
        </p>
        {authError && <div role="alert">{authError}</div>}
        <form onSubmit={handleManualSignIn}>
          <label htmlFor="daemon-token-input">Daemon Token</label>
          <input
            id="daemon-token-input"
            type="password"
            value={manualToken}
            onChange={(e) => setManualToken(e.target.value)}
            placeholder="Paste token from .grafr/daemon.json"
          />
          <button type="submit" className="c4-btn-primary">
            Authenticate
          </button>
        </form>
      </div>
    );
  }

  const totalVisibleItems = rfNodes.length + rfEdges.length;
  const isExplorer = mode === 'explorer';
  const staticSnapshot = staticMode ? getStaticSnapshot() : null;
  const showOnboardingBanner =
    !staticMode &&
    isExplorer &&
    canvasView === 'hierarchy' &&
    nav.level === 1 &&
    nav.conceptStack.length === 0 &&
    !onboardingDismissed &&
    Boolean(hierarchy) &&
    (hierarchy?.nodes.length ?? 0) > 0 &&
    (hierarchy?.nodes.every((n) => n.kind === 'unmapped_cluster') ?? false);

  const activeNavConcept =
    nav.l1Parent ??
    (nav.conceptStack.length > 0 ? nav.conceptStack[nav.conceptStack.length - 1] : undefined);

  const handleJumpToCapability = (cap: { id: string; label: string }) => {
    setCanvasView('hierarchy');
    setSelectedNode(null);
    setSelectedEdge(null);
    setNeighborhood(null);
    const hasSubConcepts = (overview?.capabilities ?? []).some((c) =>
      (c.broader_iris ?? []).includes(cap.id),
    );
    if (hasSubConcepts) {
      setNav({ level: 1, conceptStack: [{ id: cap.id, label: cap.label }] });
    } else {
      setNav({ level: 2, conceptStack: [], l1Parent: { id: cap.id, label: cap.label } });
    }
    setActiveDrawer('none');
  };

  const handleFocusRecipeTarget = (target: {
    id: string;
    label: string;
    kind: string;
    repo_path?: string;
  }) => {
    setCanvasView('hierarchy');
    setSelectedEdge(null);
    if (target.kind === 'module') {
      setNav({
        level: 3,
        conceptStack: [],
        l2Parent: { id: target.id, label: target.label },
      });
    } else if (target.id.includes('#') && target.id.startsWith('urn:grafr:entity:')) {
      const modIri = target.id.split('#')[0]!;
      setNav({
        level: 3,
        conceptStack: [],
        l2Parent: { id: modIri, label: target.repo_path ?? modIri.replace('urn:grafr:entity:', '') },
        focusEntity: { id: target.id, label: target.label },
      });
    }
    handleSelectNodeByIri(target);
    setActiveDrawer('none');
  };

  return (
    <div className={`studio-root ${isExplorer ? 'studio-mode-explorer' : 'studio-mode-architect'}`} data-testid="studio-authenticated">
      <header className="studio-header">
        <div className="studio-brand">
          <strong>Grafr Studio</strong>
          {session?.worktree && <span className="worktree-pill">{session.worktree}</span>}
          {staticMode ? (
            <span className="snapshot-pill" data-testid="static-snapshot-pill">
              Read-Only Snapshot · Commit {staticSnapshot?.commit_sha ?? 'HEAD'} · Generated{' '}
              {formatSnapshotDate(staticSnapshot?.generated_at)}
            </span>
          ) : (
            <span className="ws-status" data-ws-connected={wsConnected ? 'true' : 'false'}>
              {wsConnected ? (isExplorer ? 'Live' : 'Live WS') : isExplorer ? 'Offline' : 'WS Offline'}
              {!isExplorer && lastWsEventName ? ` · ${lastWsEventName}` : ''}
            </span>
          )}
          <span
            className="items-pill"
            data-testid="visible-items-counter"
            data-visible-total={totalVisibleItems}
          >
            {totalVisibleItems} / 149 items ({rfNodes.length} nodes, {rfEdges.length} edges)
          </span>
          <div className="mode-toggle" role="group" aria-label="Studio audience mode">
            <button
              type="button"
              data-testid="mode-toggle-explorer"
              aria-pressed={isExplorer}
              className={`mode-toggle-btn ${isExplorer ? 'active' : ''}`}
              onClick={() => handleSetMode('explorer')}
            >
              Explorer
            </button>
            <button
              type="button"
              data-testid="mode-toggle-architect"
              aria-pressed={!isExplorer}
              className={`mode-toggle-btn ${!isExplorer ? 'active' : ''}`}
              onClick={() => handleSetMode('architect')}
            >
              Architect
            </button>
          </div>
        </div>

        {isExplorer ? (
          <div className="explorer-header-actions" role="navigation" aria-label="Explorer tools">
            <GlobalSearchBar onSelectResult={handleSearchSelect} includeTests={includeTests} />
            <button
              type="button"
              data-testid="system-overview-btn"
              className={activeDrawer === 'overview' ? 'c4-btn-primary' : 'c4-btn-secondary'}
              onClick={() => setActiveDrawer((d) => (d === 'overview' ? 'none' : 'overview'))}
            >
              System Overview
            </button>
            <button
              type="button"
              data-testid="manager-recipes-btn"
              className={activeDrawer === 'recipes' ? 'c4-btn-primary' : 'c4-btn-secondary'}
              onClick={() => setActiveDrawer((d) => (d === 'recipes' ? 'none' : 'recipes'))}
            >
              Manager Recipes
            </button>
            {!staticMode && (
              <>
                <button
                  type="button"
                  data-testid="review-diff-toggle"
                  aria-pressed={reviewMode}
                  className={reviewMode ? 'c4-btn-primary' : 'c4-btn-secondary'}
                  onClick={handleToggleReviewMode}
                >
                  Review Changes vs. HEAD
                </button>
                <button
                  type="button"
                  className={activeDrawer === 'semantic' ? 'c4-btn-primary' : 'c4-btn-secondary'}
                  onClick={() => setActiveDrawer((d) => (d === 'semantic' ? 'none' : 'semantic'))}
                >
                  Capability Map
                </button>
                <button
                  type="button"
                  className={activeDrawer === 'composer' ? 'c4-btn-primary' : 'c4-btn-secondary'}
                  onClick={() => setActiveDrawer((d) => (d === 'composer' ? 'none' : 'composer'))}
                >
                  Change Requests{plan?.active ? ` (${plan.unsatisfied_count})` : ''}
                  {planDraft?.has_draft ? ' · Draft' : ''}
                </button>
                <button
                  type="button"
                  className="c4-btn-secondary"
                  onClick={() => scheduleRefresh({ graph: true, plan: true, shapes: true })}
                >
                  Refresh
                </button>
                <button
                  type="button"
                  className="c4-btn-secondary"
                  onClick={() => void handleSignOut()}
                >
                  Sign Out
                </button>
              </>
            )}
          </div>
        ) : (
          <div className="button-bar" role="navigation" aria-label="Studio drawers">
            <button
              type="button"
              data-testid="system-overview-btn"
              className={activeDrawer === 'overview' ? 'c4-btn-primary' : 'c4-btn-secondary'}
              onClick={() => setActiveDrawer((d) => (d === 'overview' ? 'none' : 'overview'))}
            >
              System Overview
            </button>
            <button
              type="button"
              data-testid="manager-recipes-btn"
              className={activeDrawer === 'recipes' ? 'c4-btn-primary' : 'c4-btn-secondary'}
              onClick={() => setActiveDrawer((d) => (d === 'recipes' ? 'none' : 'recipes'))}
            >
              Manager Recipes
            </button>
            {!staticMode && (
              <>
                <button
                  type="button"
                  data-testid="review-diff-toggle"
                  aria-pressed={reviewMode}
                  className={reviewMode ? 'c4-btn-primary' : 'c4-btn-secondary'}
                  onClick={handleToggleReviewMode}
                >
                  Review Changes vs. HEAD
                </button>
                <button
                  type="button"
                  className={activeDrawer === 'plan' ? 'c4-btn-primary' : 'c4-btn-secondary'}
                  onClick={() => setActiveDrawer((d) => (d === 'plan' ? 'none' : 'plan'))}
                >
                  Change Plan{plan?.active ? ` (${plan.unsatisfied_count})` : ''}
                  {planDraft?.has_draft ? ' · Draft' : ''}
                </button>
                <button
                  type="button"
                  className={activeDrawer === 'semantic' ? 'c4-btn-primary' : 'c4-btn-secondary'}
                  onClick={() => setActiveDrawer((d) => (d === 'semantic' ? 'none' : 'semantic'))}
                >
                  Semantic &amp; Curation
                </button>
                <button
                  type="button"
                  className={activeDrawer === 'shapes' ? 'c4-btn-primary' : 'c4-btn-secondary'}
                  onClick={() => setActiveDrawer((d) => (d === 'shapes' ? 'none' : 'shapes'))}
                >
                  SHACL &amp; Verify
                </button>
                <button
                  type="button"
                  className={activeDrawer === 'sparql' ? 'c4-btn-primary' : 'c4-btn-secondary'}
                  onClick={() => setActiveDrawer((d) => (d === 'sparql' ? 'none' : 'sparql'))}
                >
                  SPARQL Workbench
                </button>
                <button
                  type="button"
                  className="c4-btn-secondary"
                  onClick={() => void handleSignOut()}
                >
                  Sign Out
                </button>
              </>
            )}
          </div>
        )}
      </header>

      <div className="studio-subbar">
        <nav className="breadcrumb-nav" aria-label="C4 hierarchy">
          <button
            type="button"
            className={
              nav.level === 1 && nav.conceptStack.length === 0
                ? 'c4-btn-primary'
                : 'c4-btn-secondary'
            }
            onClick={() => {
              setSelectedNode(null);
              setSelectedEdge(null);
              setCanvasView('hierarchy');
              setNav({ level: 1, conceptStack: [] });
            }}
          >
            {isExplorer ? 'All Capabilities' : 'Level 1: Clusters'}
          </button>

          {nav.conceptStack.map((concept, idx) => {
            const isCurrent =
              nav.level === 1 && idx === nav.conceptStack.length - 1 && !nav.l1Parent;
            return (
              <span key={concept.id} className="breadcrumb-segment">
                <span className="breadcrumb-sep">/</span>
                <button
                  type="button"
                  className={isCurrent ? 'c4-btn-primary' : 'c4-btn-secondary'}
                  onClick={() => {
                    setSelectedNode(null);
                    setSelectedEdge(null);
                    setCanvasView('hierarchy');
                    setNav({
                      level: 1,
                      conceptStack: nav.conceptStack.slice(0, idx + 1),
                    });
                  }}
                >
                  {concept.label}
                </button>
              </span>
            );
          })}

          {nav.l1Parent && (
            <>
              <span className="breadcrumb-sep">/</span>
              <button
                type="button"
                className={nav.level === 2 ? 'c4-btn-primary' : 'c4-btn-secondary'}
                onClick={() => {
                  setSelectedNode(null);
                  setSelectedEdge(null);
                  setCanvasView('hierarchy');
                  setNav({
                    level: 2,
                    conceptStack: nav.conceptStack,
                    l1Parent: nav.l1Parent,
                  });
                }}
              >
                {nav.l1Parent.label}
              </button>
            </>
          )}

          {!nav.l1Parent && nav.level >= 2 && (
            <>
              <span className="breadcrumb-sep">/</span>
              <button
                type="button"
                className={nav.level === 2 ? 'c4-btn-primary' : 'c4-btn-secondary'}
                onClick={() => {
                  setSelectedNode(null);
                  setSelectedEdge(null);
                  setCanvasView('hierarchy');
                  setNav({ level: 2, conceptStack: [] });
                }}
              >
                {isExplorer ? 'Components' : 'Level 2: Modules'}
              </button>
            </>
          )}

          {nav.l2Parent && (
            <>
              <span className="breadcrumb-sep">/</span>
              <button
                type="button"
                className={
                  nav.level === 3 && !nav.focusEntity ? 'c4-btn-primary' : 'c4-btn-secondary'
                }
                onClick={() => {
                  setCanvasView('hierarchy');
                  setNav({
                    level: 3,
                    conceptStack: nav.conceptStack,
                    l1Parent: nav.l1Parent,
                    l2Parent: nav.l2Parent,
                  });
                }}
              >
                {nav.l2Parent.label}
              </button>
            </>
          )}

          {nav.focusEntity && (
            <>
              <span className="breadcrumb-sep">/</span>
              <span className="items-pill">
                {isExplorer ? nav.focusEntity.label : `Focus: ${nav.focusEntity.label}`}
              </span>
            </>
          )}

          {nav.level === 1 && nav.conceptStack.length > 0 && canvasView === 'hierarchy' && (
            <button
              type="button"
              className="c4-btn-secondary view-components-btn"
              onClick={() => {
                const top = nav.conceptStack[nav.conceptStack.length - 1]!;
                setSelectedNode(null);
                setSelectedEdge(null);
                setNav({
                  level: 2,
                  conceptStack: nav.conceptStack.slice(0, -1),
                  l1Parent: top,
                });
              }}
            >
              View Components
            </button>
          )}

          {isExplorer &&
            nav.level === 1 &&
            nav.conceptStack.length === 0 &&
            hierarchy?.unwrapped_root_label &&
            canvasView === 'hierarchy' && (
              <span className="items-pill" data-testid="unwrapped-root-pill">
                Inside: {hierarchy.unwrapped_root_label}
              </span>
            )}
        </nav>

        {isExplorer && canvasView === 'hierarchy' && (
          <div className="lens-toolbar" role="toolbar" aria-label="Explorer scope filters">
            {nav.level === 2 && (
              <label className="filter-toggle">
                <input
                  type="checkbox"
                  checked={showNeighbors}
                  onChange={(e) => setShowNeighbors(e.target.checked)}
                />
                <span>Show Connected Neighbors</span>
              </label>
            )}
            <label className="filter-toggle">
              <input
                type="checkbox"
                checked={includeTests}
                onChange={(e) => setIncludeTests(e.target.checked)}
              />
              <span>Show Tests &amp; Fixtures</span>
            </label>
          </div>
        )}

        {!isExplorer && (
          <div className="lens-toolbar" role="toolbar" aria-label="Lenses and relation filters">
            <div className="button-bar" role="group" aria-label="Architectural lens">
              <button
                type="button"
                className={lens === 'domain' ? 'c4-btn-primary' : 'c4-btn-secondary'}
                aria-pressed={lens === 'domain'}
                onClick={() => setLens('domain')}
              >
                Domain Lens
              </button>
              <button
                type="button"
                className={lens === 'role' ? 'c4-btn-primary' : 'c4-btn-secondary'}
                aria-pressed={lens === 'role'}
                onClick={() => setLens('role')}
              >
                Role / Layer
              </button>
              <button
                type="button"
                className={lens === 'contract' ? 'c4-btn-primary' : 'c4-btn-secondary'}
                aria-pressed={lens === 'contract'}
                onClick={() => setLens('contract')}
              >
                Contract Link
              </button>
            </div>

            <label className="filter-toggle">
              <input
                type="checkbox"
                checked={includeHeuristic}
                onChange={(e) => setIncludeHeuristic(e.target.checked)}
              />
              <span>Include Heuristic Relations</span>
            </label>

            <label className="filter-toggle">
              <input
                type="checkbox"
                checked={includeUtilities}
                onChange={(e) => setIncludeUtilities(e.target.checked)}
              />
              <span>Include Utilities</span>
            </label>

            <label className="filter-toggle">
              <input
                type="checkbox"
                checked={includeTests}
                onChange={(e) => setIncludeTests(e.target.checked)}
              />
              <span>Show Tests &amp; Fixtures</span>
            </label>
          </div>
        )}
      </div>

      {canvasView === 'flow' && flowTarget && (
        <div className="flow-banner" data-testid="flow-view-banner" role="region" aria-label="Flow view controls">
          <div className="button-bar">
            <button
              type="button"
              className="c4-btn-secondary"
              onClick={() => setCanvasView('hierarchy')}
            >
              Back to Map
            </button>
            <strong>Flow around {flowData?.focal_label ?? flowTarget.label}</strong>
          </div>
          <div className="button-bar">
            <div className="mode-toggle" role="group" aria-label="Flow direction">
              <button
                type="button"
                className={`mode-toggle-btn ${flowDirection === 'upstream' ? 'active' : ''}`}
                aria-pressed={flowDirection === 'upstream'}
                onClick={() => setFlowDirection('upstream')}
              >
                Upstream
              </button>
              <button
                type="button"
                className={`mode-toggle-btn ${flowDirection === 'both' ? 'active' : ''}`}
                aria-pressed={flowDirection === 'both'}
                onClick={() => setFlowDirection('both')}
              >
                Both
              </button>
              <button
                type="button"
                className={`mode-toggle-btn ${flowDirection === 'downstream' ? 'active' : ''}`}
                aria-pressed={flowDirection === 'downstream'}
                onClick={() => setFlowDirection('downstream')}
              >
                Downstream
              </button>
            </div>
            <label className="filter-toggle">
              <span>Depth</span>
              <select
                aria-label="Flow depth"
                value={flowDepth}
                onChange={(e) => setFlowDepth(Number(e.target.value))}
              >
                <option value={1}>1</option>
                <option value={2}>2</option>
                <option value={3}>3</option>
                <option value={4}>4</option>
              </select>
            </label>
          </div>
        </div>
      )}

      {showOnboardingBanner && (
        <div className="onboarding-banner" data-testid="explorer-onboarding-banner" role="status">
          <div className="onboarding-copy">
            <strong>Viewing automatic code structure</strong>
            <span>
              No Business Capability Map has been generated yet. Generate one to group this codebase
              into plain-English product areas (you can preview estimated cost first).
            </span>
          </div>
          <div className="button-bar">
            <button
              type="button"
              className="c4-btn-primary"
              onClick={() => setActiveDrawer('semantic')}
            >
              Generate Business Capability Map
            </button>
            <button
              type="button"
              className="c4-btn-secondary"
              onClick={() => setOnboardingDismissed(true)}
            >
              Dismiss
            </button>
          </div>
        </div>
      )}

      {liveVerifyBanner && (
        <div
          className={`verification-banner ${liveVerifyBanner.passed ? 'passed' : 'failed'}`}
          data-testid="live-verification-banner"
          role="status"
        >
          {isExplorer ? (
            <>
              <strong>Checks {liveVerifyBanner.passed ? 'PASSED' : 'FAILED'}</strong> —{' '}
              {liveVerifyBanner.shaclViolationCount > 0
                ? `${liveVerifyBanner.shaclViolationCount} guardrail issues · `
                : ''}
              {liveVerifyBanner.unsatisfiedPlanCount} pending change items
            </>
          ) : (
            <>
              <strong>
                Verification {liveVerifyBanner.passed ? 'PASSED' : 'FAILED'}
              </strong>{' '}
              — Governance: {liveVerifyBanner.governancePassed ? 'OK' : 'FAIL'} · Semantic Gate:{' '}
              {liveVerifyBanner.semanticPassed ? 'OK' : 'FAIL'} ({liveVerifyBanner.shaclViolationCount}{' '}
              SHACL violations, {liveVerifyBanner.unsatisfiedPlanCount} pending plan ops) · Behavioral
              Gate: {liveVerifyBanner.behavioralPassed ? 'OK' : 'FAIL'}
            </>
          )}
        </div>
      )}

      {layoutMeta.truncated && (
        <div className="truncation-banner" data-testid="truncation-banner" role="status">
          {isExplorer ? (
            <>
              Showing the most important {totalVisibleItems} items to keep this map readable —{' '}
              {layoutMeta.hiddenNodeCount} items and {layoutMeta.hiddenEdgeCount} connections hidden.
              Explore inside an area or search to see more.
            </>
          ) : (
            <>
              Capped under 150 visible items for deterministic readability —{' '}
              {layoutMeta.hiddenNodeCount} nodes and {layoutMeta.hiddenEdgeCount} edges hidden at
              this zoom slice. Drill down or focus an entity to inspect deeper details.
            </>
          )}
        </div>
      )}

      {canvasView === 'hierarchy' && graphError && (
        <div className="drawer-error" role="alert">
          {graphError}
        </div>
      )}

      {canvasView === 'flow' && flowError && (
        <div className="drawer-error" role="alert">
          {flowError}
        </div>
      )}

      {errorMessage && (
        <div
          className="drawer-error"
          data-testid="studio-error-banner"
          role="alert"
          style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}
        >
          <span>{errorMessage}</span>
          <button
            type="button"
            className="c4-btn-secondary"
            onClick={() => setErrorMessage(null)}
          >
            Dismiss
          </button>
        </div>
      )}

      {(planDraft?.has_draft && !draftBannerDismissed) ||
      activeDrawer === 'composer' ||
      activeDrawer === 'plan' ? (
        <PlanDraftReviewCard
          draft={planDraft}
          hasActivePlan={Boolean(plan?.active)}
          busy={draftBusy}
          error={draftError}
          onApprove={handleApproveDraft}
          onDiscard={handleDiscardDraft}
          onSimulate={planDraft?.has_draft ? handleSimulateDraft : undefined}
          onClose={
            planDraft?.has_draft && activeDrawer !== 'composer' && activeDrawer !== 'plan'
              ? () => setDraftBannerDismissed(true)
              : undefined
          }
        />
      ) : null}

      <div className="studio-workspace">
        <StudioCanvas
          nodes={rfNodes}
          edges={rfEdges}
          loading={hierarchyLoading || flowLoading || layoutLoading}
          onInit={handleCanvasInit}
          onNodesChange={onNodesChange}
          onNodeClick={handleCanvasNodeClick}
          onEdgeClick={handleCanvasEdgeClick}
          onConnect={handleCanvasConnect}
        />

        <Suspense fallback={null}>
          {activeDrawer === 'composer' && isExplorer && (
            <ChangeRequestComposer
              plan={plan}
              selectedNode={selectedNode}
              navConcept={activeNavConcept}
              navModule={nav.l2Parent}
              includeHeuristic={includeHeuristic}
              lastVerification={lastVerification}
              refreshTick={graphTick + planTick}
              onMutate={handlePlanMutate}
              onInstallTemplate={handleInstallShapeTemplate}
              onRunVerify={handleRunVerify}
              onClose={() => setActiveDrawer('none')}
            />
          )}

          {activeDrawer === 'plan' && !isExplorer && (
            <ChangePlanDrawer
              plan={plan}
              includeHeuristic={includeHeuristic}
              lastVerification={lastVerification}
              canvasConnectionMode={canvasConnectionMode}
              onChangeCanvasConnectionMode={setCanvasConnectionMode}
              onMutate={handlePlanMutate}
              onRunVerify={handleRunVerify}
              onClose={() => setActiveDrawer('none')}
            />
          )}

          {activeDrawer === 'semantic' && (
            <SemanticCurationDrawer
              visibleNodes={hierarchy?.nodes ?? []}
              neighborhood={neighborhood}
              enrichProgress={enrichProgress}
              onEnrich={handleEnrichSemantics}
              onCurate={handleCurateSemantics}
              onClose={() => setActiveDrawer('none')}
            />
          )}

          {activeDrawer === 'shapes' && !isExplorer && (
            <ShaclShapesDrawer
              shapes={shapes}
              lastVerification={lastVerification}
              onInstallTemplate={handleInstallShapeTemplate}
              onRunVerify={handleRunVerify}
              onClose={() => setActiveDrawer('none')}
            />
          )}

          {activeDrawer === 'review' && (
            <ReviewDiffDrawer
              diff={graphDiff}
              loading={diffLoading}
              error={diffError}
              plan={plan}
              lastVerification={lastVerification}
              busy={draftBusy}
              onRefresh={() => setDiffTick((t) => t + 1)}
              onRunVerify={(m) => handleRunVerify(!isExplorer, m)}
              onCompletePlan={() =>
                handlePlanMutate({
                  action: 'complete',
                  force: false,
                  include_heuristic: includeHeuristic,
                })
              }
              onClose={() => setActiveDrawer('none')}
            />
          )}

          {activeDrawer === 'overview' && (
            <ExecutiveOverviewDrawer
              overview={overview}
              loading={overviewLoading}
              error={overviewError}
              isStaticPortal={staticMode}
              onSelectCapability={(cap: PortalConcept) =>
                handleJumpToCapability({ id: cap.iri, label: cap.pref_label })
              }
              onOpenRecipes={(tab) => {
                setRecipesTab(tab ?? 'paths');
                setActiveDrawer('recipes');
              }}
              onRefresh={() => setOverviewTick((t) => t + 1)}
              onClose={() => setActiveDrawer('none')}
            />
          )}

          {activeDrawer === 'recipes' && (
            <ManagerRecipesDrawer
              overview={overview}
              overviewLoading={overviewLoading}
              overviewError={overviewError}
              initialTab={recipesTab}
              highlightedCount={pathHighlightedIris.size}
              onHighlightPathIris={(iris) => setPathHighlightedIris(new Set(iris))}
              onClearHighlights={() => setPathHighlightedIris(new Set())}
              onFocusCapability={handleJumpToCapability}
              onFocusTarget={handleFocusRecipeTarget}
              onOpenBlastRadius={handleFocusRecipeTarget}
              onClose={() => setActiveDrawer('none')}
            />
          )}

          {activeDrawer === 'sparql' && !isExplorer && !staticMode && (
            <SparqlWorkbenchDrawer
              highlightedCount={highlightedIris.size}
              onExecute={handleExecuteSparql}
              onClearHighlights={() => setHighlightedIris(new Set())}
              onClose={() => setActiveDrawer('none')}
            />
          )}
        </Suspense>

        {isExplorer ? (
          activeDrawer !== 'composer' &&
          activeDrawer !== 'review' &&
          activeDrawer !== 'overview' &&
          activeDrawer !== 'recipes' && (
            <ExplorerInspector
              selectedNode={selectedNode}
              selectedEdge={selectedEdge}
              neighborhood={neighborhood}
              includeHeuristic={includeHeuristic}
              refreshTick={graphTick}
              onSelectNodeByIri={handleSelectNodeByIri}
              onOpenFlowCanvas={handleOpenFlowCanvas}
              onRequestChangeHere={(target) => {
                setSelectedNode(target);
                setActiveDrawer('composer');
              }}
              onForbidEdge={(edge) => {
                void runWithErrorBanner(
                  () =>
                    handlePlanMutate({
                      action: 'forbid_relation',
                      source: edge.source,
                      target: edge.target,
                      relation_kind: edge.kind === 'calls' ? 'calls' : 'dependsOn',
                    }),
                  'Failed to block connection',
                );
              }}
              onClose={() => {
                setSelectedNode(null);
                setSelectedEdge(null);
              }}
            />
          )
        ) : (
          <NeighborhoodInspector
            level={nav.level}
            selectedNode={selectedNode}
            selectedEdge={selectedEdge}
            neighborhood={neighborhood}
            neighborhoodHops={neighborhoodHops}
            loading={neighborhoodLoading}
            error={neighborhoodError}
            onChangeHops={(h) => setNeighborhoodHops(h)}
            onFocusEntity={(iri) => {
              const label = selectedNode?.label ?? iri;
              setNav((prev) => ({
                ...prev,
                level: 3,
                focusEntity: { id: iri, label },
              }));
            }}
            onForbidEdge={(edge) => {
              void runWithErrorBanner(
                () =>
                  handlePlanMutate({
                    action: 'forbid_relation',
                    source: edge.source,
                    target: edge.target,
                    relation_kind: edge.kind === 'calls' ? 'calls' : 'dependsOn',
                  }),
                'Failed to forbid relation',
              );
            }}
            onPromoteTarget={(iri) => {
              void runWithErrorBanner(
                () => handleCurateSemantics({ action: 'promote', targets: [iri] }),
                'Failed to promote target',
              );
            }}
            onRejectTarget={(iri) => {
              void runWithErrorBanner(
                () => handleCurateSemantics({ action: 'reject', targets: [iri] }),
                'Failed to reject target',
              );
            }}
            onClose={() => {
              setSelectedNode(null);
              setSelectedEdge(null);
            }}
          />
        )}
      </div>
    </div>
  );
}
