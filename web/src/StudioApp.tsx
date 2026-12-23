import {
  Background,
  Controls,
  MiniMap,
  ReactFlow,
  useNodesState,
  type Connection,
  type Edge,
  type Node,
  type NodeTypes,
  type ReactFlowInstance,
} from '@xyflow/react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ApiError,
  buildEventsWebSocketUrl,
  extractAndScrubLaunchToken,
  studioApi,
} from './api';
import {
  displayNodeName,
  persistStudioMode,
  resolveInitialStudioMode,
  type StudioMode,
} from './audience';
import { C4NodeCard } from './components/C4NodeCard';
import { ChangePlanDrawer } from './components/ChangePlanDrawer';
import { ChangeRequestComposer } from './components/ChangeRequestComposer';
import { ExplorerInspector } from './components/ExplorerInspector';
import { GlobalSearchBar } from './components/GlobalSearchBar';
import { NeighborhoodInspector } from './components/NeighborhoodInspector';
import { SemanticCurationDrawer } from './components/SemanticCurationDrawer';
import { ShaclShapesDrawer } from './components/ShaclShapesDrawer';
import { SparqlWorkbenchDrawer } from './components/SparqlWorkbenchDrawer';
import {
  computeDeterministicC4Layout,
  computeDeterministicFlowLayout,
  type C4EdgeData,
  type C4NodeData,
} from './layout';
import type {
  C4Level,
  ControlPlaneEvent,
  EnrichJobStatus,
  FlowDirection,
  FlowGraphResponse,
  HierarchyEdge,
  HierarchyLens,
  HierarchyNode,
  HierarchyResponse,
  InstallShapeTemplateRequest,
  NeighborhoodResponse,
  PlanMutateRequest,
  ReconciliationPlanReport,
  SearchResultItem,
  SemanticCurateRequest,
  SemanticEnrichRequest,
  SessionStatusResponse,
  ShapesListReport,
  VerificationReport,
} from './types';

const NODE_TYPES: NodeTypes = {
  c4Node: C4NodeCard,
};

interface NavScope {
  level: C4Level;
  conceptStack: Array<{ id: string; label: string }>;
  l1Parent?: { id: string; label: string };
  l2Parent?: { id: string; label: string };
  focusEntity?: { id: string; label: string };
}

export function StudioApp() {
  const [initialLaunchToken] = useState<string | null>(() => extractAndScrubLaunchToken());
  const [mode, setMode] = useState<StudioMode>(() => resolveInitialStudioMode());
  const [authState, setAuthState] = useState<'bootstrapping' | 'authenticated' | 'unauthenticated'>(
    'bootstrapping',
  );
  const [session, setSession] = useState<SessionStatusResponse | null>(null);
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
  const [refreshTick, setRefreshTick] = useState(0);
  const [onboardingDismissed, setOnboardingDismissed] = useState(false);
  const [enrichProgress, setEnrichProgress] = useState<EnrichJobStatus | null>(null);
  const [layoutVersion, setLayoutVersion] = useState(0);
  const rfInstanceRef = useRef<ReactFlowInstance<
    Node<C4NodeData, 'c4Node'>,
    Edge<C4EdgeData>
  > | null>(null);
  const selectedNodeIdRef = useRef<string | null>(null);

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

  // Inspector, Drawers & SPARQL highlight state
  const [activeDrawer, setActiveDrawer] = useState<
    'none' | 'plan' | 'composer' | 'semantic' | 'shapes' | 'sparql'
  >('none');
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

  const effectiveLens: HierarchyLens = mode === 'explorer' ? 'domain' : lens;
  const effectiveIncludeNeighbors = mode === 'explorer' ? showNeighbors : true;
  const effectiveAutoUnwrap =
    mode === 'explorer' && nav.level === 1 && nav.conceptStack.length === 0;

  selectedNodeIdRef.current = selectedNode?.id ?? null;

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

  const handleSetMode = useCallback((nextMode: StudioMode) => {
    setMode(nextMode);
    persistStudioMode(nextMode);
    if (nextMode === 'explorer') {
      setHighlightedIris(new Set());
    }
    setRfNodes((prev) =>
      prev.map((n) => ({
        ...n,
        data: {
          ...n.data,
          mode: nextMode,
          ...(nextMode === 'explorer' ? { sparqlHighlighted: false } : {}),
        },
      })),
    );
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
          setAuthState('unauthenticated');
          setAuthError(err instanceof Error ? err.message : 'Failed to connect to daemon');
        }
      }
    }

    void bootstrap();
  }, [initialLaunchToken]);

  useEffect(() => {
    if (authState !== 'authenticated') {
      setWsConnected(false);
      return;
    }
    const REFRESH_EVENTS = new Set([
      'index_updated',
      'bindings_relocated',
      'drift_detected',
      'plan_updated',
      'semantic_updated',
      'shapes_updated',
      'graph_updated',
      'verification_completed',
      'resync_required',
    ]);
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

          if (REFRESH_EVENTS.has(ev.event)) {
            setRefreshTick((t) => t + 1);
          }
        } catch {
          setRefreshTick((t) => t + 1);
        }
      };
    };

    connect();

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
  }, [authState]);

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
    setFlowTarget(target);
    setCanvasView('flow');
    setSelectedEdge(null);
  }, []);

  const handlePlanMutate = useCallback(async (req: PlanMutateRequest) => {
    const res = await studioApi.mutatePlan(req);
    setPlan(res.plan);
    setRefreshTick((t) => t + 1);
  }, []);

  const handleRunVerify = useCallback(
    async (allowGovernanceEdits: boolean) => {
      const report = await studioApi.runVerification({
        allow_governance_edits: allowGovernanceEdits,
        include_heuristic: includeHeuristic,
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
      setRefreshTick((t) => t + 1);
    },
    [includeHeuristic],
  );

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

  const handleEnrichSemantics = useCallback(async (req: SemanticEnrichRequest) => {
    const result = await studioApi.startOrRunEnrichment({
      ...req,
      async_job: !req.dry_run ? true : undefined,
    });
    if (result.kind === 'async') {
      setEnrichProgress(result.job);
      return null;
    }
    if (!req.dry_run) {
      setRefreshTick((t) => t + 1);
    }
    return result.report;
  }, []);

  const handleCurateSemantics = useCallback(async (req: SemanticCurateRequest) => {
    const res = await studioApi.curateSemantics(req);
    setRefreshTick((t) => t + 1);
    return res;
  }, []);

  const handleInstallShapeTemplate = useCallback(async (req: InstallShapeTemplateRequest) => {
    await studioApi.installShapeTemplate(req);
    setRefreshTick((t) => t + 1);
  }, []);

  const handleExecuteSparql = useCallback(
    async (params: { query: string; confirm_update: boolean }) => {
      const res = await studioApi.executeSparql(params);
      setHighlightedIris(new Set(res.matched_iris ?? []));
      if (res.kind === 'update') {
        setRefreshTick((t) => t + 1);
      }
      return res;
    },
    [],
  );

  // Load hierarchy slice whenever navigation, lens, filters, or live refresh changes
  useEffect(() => {
    if (authState !== 'authenticated') {
      return;
    }
    let cancelled = false;

    async function loadHierarchy() {
      try {
        const hierRes = await studioApi.getHierarchy({
          level: nav.level,
          lens: effectiveLens,
          parent: activeParent,
          focus: nav.level === 3 ? nav.focusEntity?.id : undefined,
          include_heuristic: includeHeuristic,
          include_utilities: includeUtilities,
          include_tests: includeTests,
          include_neighbors: effectiveIncludeNeighbors,
          auto_unwrap_single_root: effectiveAutoUnwrap,
        });
        if (cancelled) return;
        setHierarchy(hierRes);
        setGraphError(null);
      } catch (err) {
        if (!cancelled) {
          setGraphError(err instanceof Error ? err.message : 'Failed to load hierarchy');
        }
      }
    }

    void loadHierarchy();
    return () => {
      cancelled = true;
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
    refreshTick,
  ]);

  // Load Change Plan & SHACL shapes independently so navigation clicks never block on them
  useEffect(() => {
    if (authState !== 'authenticated') {
      return;
    }
    let cancelled = false;

    async function loadPlanAndShapes() {
      try {
        const [planRes, shapesRes] = await Promise.all([
          studioApi.getPlan(includeHeuristic),
          studioApi.getShapes(),
        ]);
        if (cancelled) return;
        setPlan(planRes);
        setShapes(shapesRes);
      } catch {
        // Keep last loaded plan/shapes on transient errors
      }
    }

    void loadPlanAndShapes();
    return () => {
      cancelled = true;
    };
  }, [authState, includeHeuristic, refreshTick]);

  // Fetch Flow Graph when Flow Canvas View is active
  useEffect(() => {
    if (authState !== 'authenticated' || canvasView !== 'flow' || !flowTarget) {
      return;
    }
    let cancelled = false;

    async function loadFlow() {
      if (!flowTarget) return;
      try {
        const res = await studioApi.getFlow({
          iri: flowTarget.id,
          direction: flowDirection,
          depth: flowDepth,
          include_heuristic: includeHeuristic,
        });
        if (cancelled) return;
        setFlowData(res);
        setFlowError(null);
      } catch (err) {
        if (!cancelled) {
          setFlowError(err instanceof Error ? err.message : 'Failed to load flow map');
        }
      }
    }

    void loadFlow();
    return () => {
      cancelled = true;
    };
  }, [authState, canvasView, flowTarget, flowDirection, flowDepth, includeHeuristic, refreshTick]);

  // Run deterministic ELK layered layout whenever active graph view, plan, mode, selection, or SPARQL highlights change
  useEffect(() => {
    if (canvasView === 'flow') {
      if (!flowData) {
        return;
      }
      let cancelled = false;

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
            plan,
            selectedNodeId: selectedNodeIdRef.current,
            onDrillDown: handleDrillDown,
            onInspect: handleInspect,
          });
          if (cancelled) return;
          setRfNodes(result.nodes);
          setRfEdges(result.edges);
          setLayoutMeta({
            truncated: result.truncated,
            hiddenNodeCount: result.hiddenNodeCount,
            hiddenEdgeCount: result.hiddenEdgeCount,
          });
          setLayoutVersion((v) => v + 1);
        } catch (err) {
          if (!cancelled) {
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
          plan,
          highlightedIris,
          selectedNodeId: selectedNodeIdRef.current,
          onDrillDown: handleDrillDown,
          onInspect: handleInspect,
        });
        if (cancelled) return;
        setRfNodes(result.nodes);
        setRfEdges(result.edges);
        setLayoutMeta({
          truncated: result.truncated,
          hiddenNodeCount: result.hiddenNodeCount,
          hiddenEdgeCount: result.hiddenEdgeCount,
        });
        setLayoutVersion((v) => v + 1);
      } catch (err) {
        if (!cancelled) {
          setErrorMessage(err instanceof Error ? err.message : 'Failed to compute graph layout');
        }
      }
    }

    void runLayout();
    return () => {
      cancelled = true;
    };
  }, [
    canvasView,
    flowData,
    hierarchy,
    mode,
    plan,
    highlightedIris,
    handleDrillDown,
    handleInspect,
  ]);

  // Synchronously update selection highlight without re-running ELK layout
  useEffect(() => {
    const selId = selectedNode?.id ?? null;
    setRfNodes((prev) => {
      let changed = false;
      const next = prev.map((n) => {
        const isSel = n.id === selId;
        if (n.data.selected === isSel) {
          return n;
        }
        changed = true;
        return { ...n, data: { ...n.data, selected: isSel } };
      });
      return changed ? next : prev;
    });
  }, [selectedNode?.id]);

  // Re-fit viewport whenever a new hierarchy or flow layout commits
  useEffect(() => {
    if (layoutVersion === 0) {
      return;
    }
    const raf = window.requestAnimationFrame(() => {
      void rfInstanceRef.current?.fitView({ padding: 0.16, maxZoom: 1.05, duration: 220 });
    });
    return () => window.cancelAnimationFrame(raf);
  }, [layoutVersion]);

  // Fetch 1-2 hop neighborhood when a concrete node is inspected
  useEffect(() => {
    if (authState !== 'authenticated' || !selectedNode) {
      setNeighborhood(null);
      setNeighborhoodError(null);
      return;
    }
    if (
      selectedNode.kind === 'planned_entity' ||
      selectedNode.kind === 'planned_module' ||
      selectedNode.id.startsWith('urn:grafr:cluster:')
    ) {
      setNeighborhood(null);
      setNeighborhoodError(null);
      return;
    }

    let cancelled = false;
    setNeighborhoodLoading(true);
    setNeighborhoodError(null);

    studioApi
      .getNeighborhood({
        iri: selectedNode.id,
        hops: neighborhoodHops,
        include_heuristic: includeHeuristic,
      })
      .then((res) => {
        if (!cancelled) {
          setNeighborhood(res);
          setNeighborhoodLoading(false);
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setNeighborhoodError(
            err instanceof Error ? err.message : 'Failed to load neighborhood',
          );
          setNeighborhoodLoading(false);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [authState, selectedNode, neighborhoodHops, includeHeuristic, refreshTick]);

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
  const showOnboardingBanner =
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

  return (
    <div className={`studio-root ${isExplorer ? 'studio-mode-explorer' : 'studio-mode-architect'}`} data-testid="studio-authenticated">
      <header className="studio-header">
        <div className="studio-brand">
          <strong>Grafr Studio</strong>
          {session?.worktree && <span className="worktree-pill">{session.worktree}</span>}
          <span className="ws-status" data-ws-connected={wsConnected ? 'true' : 'false'}>
            {wsConnected ? (isExplorer ? 'Live' : 'Live WS') : isExplorer ? 'Offline' : 'WS Offline'}
            {!isExplorer && lastWsEventName ? ` · ${lastWsEventName}` : ''}
          </span>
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
            </button>
            <button
              type="button"
              className="c4-btn-secondary"
              onClick={() => setRefreshTick((t) => t + 1)}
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
          </div>
        ) : (
          <div className="button-bar" role="navigation" aria-label="Studio drawers">
            <button
              type="button"
              className={activeDrawer === 'plan' ? 'c4-btn-primary' : 'c4-btn-secondary'}
              onClick={() => setActiveDrawer((d) => (d === 'plan' ? 'none' : 'plan'))}
            >
              Change Plan{plan?.active ? ` (${plan.unsatisfied_count})` : ''}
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

      <div className="studio-workspace">
        <div className="studio-canvas-pane" data-testid="c4-canvas-pane">
          <ReactFlow
            nodes={rfNodes}
            edges={rfEdges}
            nodeTypes={NODE_TYPES}
            className="dark"
            fitView
            onlyRenderVisibleElements={false}
            zoomOnDoubleClick={false}
            onInit={(instance) => {
              rfInstanceRef.current = instance;
            }}
            onNodesChange={onNodesChange}
            onNodeClick={(_e, node) => handleInspect(node.data.node)}
            onEdgeClick={(_e, edge) => {
              if (edge.data?.edge) {
                setSelectedNode(null);
                setSelectedEdge(edge.data.edge);
              }
            }}
            onConnect={handleCanvasConnect}
          >
            <Background />
            <MiniMap pannable zoomable nodeColor="#334155" maskColor="rgba(11, 17, 32, 0.72)" />
            <Controls />
          </ReactFlow>
        </div>

        {activeDrawer === 'composer' && isExplorer && (
          <ChangeRequestComposer
            plan={plan}
            selectedNode={selectedNode}
            navConcept={activeNavConcept}
            navModule={nav.l2Parent}
            includeHeuristic={includeHeuristic}
            lastVerification={lastVerification}
            refreshTick={refreshTick}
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

        {activeDrawer === 'sparql' && !isExplorer && (
          <SparqlWorkbenchDrawer
            highlightedCount={highlightedIris.size}
            onExecute={handleExecuteSparql}
            onClearHighlights={() => setHighlightedIris(new Set())}
            onClose={() => setActiveDrawer('none')}
          />
        )}

        {isExplorer ? (
          activeDrawer !== 'composer' && (
            <ExplorerInspector
              selectedNode={selectedNode}
              selectedEdge={selectedEdge}
              neighborhood={neighborhood}
              includeHeuristic={includeHeuristic}
              refreshTick={refreshTick}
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
