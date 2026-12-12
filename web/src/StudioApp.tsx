import {
  Background,
  Controls,
  ReactFlow,
  type Connection,
  type Edge,
  type Node,
  type NodeTypes,
} from '@xyflow/react';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ApiError,
  buildEventsWebSocketUrl,
  extractAndScrubLaunchToken,
  studioApi,
} from './api';
import { C4NodeCard } from './components/C4NodeCard';
import { ChangePlanDrawer } from './components/ChangePlanDrawer';
import { NeighborhoodInspector } from './components/NeighborhoodInspector';
import { SemanticCurationDrawer } from './components/SemanticCurationDrawer';
import { ShaclShapesDrawer } from './components/ShaclShapesDrawer';
import { SparqlWorkbenchDrawer } from './components/SparqlWorkbenchDrawer';
import {
  computeDeterministicC4Layout,
  type C4EdgeData,
  type C4NodeData,
} from './layout';
import type {
  C4Level,
  ControlPlaneEvent,
  HierarchyEdge,
  HierarchyLens,
  HierarchyNode,
  HierarchyResponse,
  InstallShapeTemplateRequest,
  NeighborhoodResponse,
  PlanMutateRequest,
  ReconciliationPlanReport,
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
  l1Parent?: { id: string; label: string };
  l2Parent?: { id: string; label: string };
  focusEntity?: { id: string; label: string };
}

export function StudioApp() {
  const [initialLaunchToken] = useState<string | null>(() => extractAndScrubLaunchToken());
  const [authState, setAuthState] = useState<'bootstrapping' | 'authenticated' | 'unauthenticated'>(
    'bootstrapping',
  );
  const [session, setSession] = useState<SessionStatusResponse | null>(null);
  const [authError, setAuthError] = useState<string | null>(null);
  const [manualToken, setManualToken] = useState('');
  const [wsConnected, setWsConnected] = useState(false);
  const bootstrappedRef = useRef(false);

  // C4 Navigation & Lens state
  const [nav, setNav] = useState<NavScope>({ level: 1 });
  const [lens, setLens] = useState<HierarchyLens>('domain');
  const [includeHeuristic, setIncludeHeuristic] = useState(false);
  const [includeUtilities, setIncludeUtilities] = useState(false);
  const [refreshTick, setRefreshTick] = useState(0);

  // Graph & Layout state
  const [hierarchy, setHierarchy] = useState<HierarchyResponse | null>(null);
  const [plan, setPlan] = useState<ReconciliationPlanReport | null>(null);
  const [shapes, setShapes] = useState<ShapesListReport | null>(null);
  const [rfNodes, setRfNodes] = useState<Array<Node<C4NodeData, 'c4Node'>>>([]);
  const [rfEdges, setRfEdges] = useState<Array<Edge<C4EdgeData>>>([]);
  const [layoutMeta, setLayoutMeta] = useState({
    truncated: false,
    hiddenNodeCount: 0,
    hiddenEdgeCount: 0,
  });
  const [graphError, setGraphError] = useState<string | null>(null);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  // Inspector, Drawers & SPARQL highlight state
  const [activeDrawer, setActiveDrawer] = useState<'none' | 'plan' | 'semantic' | 'shapes' | 'sparql'>('none');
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

  const activeParent = useMemo(() => {
    if (nav.level === 2) {
      return nav.l1Parent?.id;
    }
    if (nav.level === 3) {
      return nav.l2Parent?.id;
    }
    return undefined;
  }, [nav]);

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

  const handleDrillDown = useCallback((node: HierarchyNode) => {
    const targetParent = node.drilldown_parent ?? node.id;
    setSelectedNode(null);
    setSelectedEdge(null);
    setNeighborhood(null);
    setNav((prev) => {
      if (prev.level === 1) {
        return {
          level: 2,
          l1Parent: { id: targetParent, label: node.label },
        };
      }
      if (prev.level === 2) {
        return {
          level: 3,
          l1Parent: prev.l1Parent,
          l2Parent: { id: targetParent, label: node.label },
        };
      }
      return prev;
    });
  }, []);

  const handleInspect = useCallback((node: HierarchyNode) => {
    setSelectedEdge(null);
    setSelectedNode(node);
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
    [canvasConnectionMode, handlePlanMutate, runWithErrorBanner],
  );

  const handleEnrichSemantics = useCallback(async (req: SemanticEnrichRequest) => {
    const report = await studioApi.enrichSemantics(req);
    if (!req.dry_run) {
      setRefreshTick((t) => t + 1);
    }
    return report;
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

  // Load hierarchy + plan whenever navigation, lens, filters, or live refresh changes
  useEffect(() => {
    if (authState !== 'authenticated') {
      return;
    }
    let cancelled = false;

    async function loadGraphAndPlan() {
      try {
        const [hierRes, planRes, shapesRes] = await Promise.all([
          studioApi.getHierarchy({
            level: nav.level,
            lens,
            parent: activeParent,
            focus: nav.level === 3 ? nav.focusEntity?.id : undefined,
            include_heuristic: includeHeuristic,
            include_utilities: includeUtilities,
          }),
          studioApi.getPlan(includeHeuristic),
          studioApi.getShapes(),
        ]);
        if (cancelled) return;
        setHierarchy(hierRes);
        setPlan(planRes);
        setShapes(shapesRes);
        setGraphError(null);
      } catch (err) {
        if (!cancelled) {
          setGraphError(err instanceof Error ? err.message : 'Failed to load hierarchy');
        }
      }
    }

    void loadGraphAndPlan();
    return () => {
      cancelled = true;
    };
  }, [
    authState,
    nav.level,
    activeParent,
    nav.focusEntity?.id,
    lens,
    includeHeuristic,
    includeUtilities,
    refreshTick,
  ]);

  // Run deterministic ELK layered layout whenever hierarchy, plan, selection, or SPARQL highlights change
  useEffect(() => {
    if (!hierarchy) {
      return;
    }
    let cancelled = false;

    async function runLayout() {
      if (!hierarchy) return;
      try {
        const result = await computeDeterministicC4Layout({
          level: hierarchy.level,
          nodes: hierarchy.nodes,
          edges: hierarchy.edges,
          serverTruncated: hierarchy.truncated,
          serverHiddenNodes: hierarchy.hidden_node_count,
          serverHiddenEdges: hierarchy.hidden_edge_count,
          plan,
          highlightedIris,
          selectedNodeId: selectedNode?.id ?? null,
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
  }, [hierarchy, plan, highlightedIris, selectedNode?.id, handleDrillDown, handleInspect]);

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

  return (
    <div className="studio-root" data-testid="studio-authenticated">
      <header className="studio-header">
        <div className="studio-brand">
          <strong>Grafr Studio</strong>
          {session?.worktree && <span className="worktree-pill">{session.worktree}</span>}
          <span className="ws-status" data-ws-connected={wsConnected ? 'true' : 'false'}>
            {wsConnected ? 'Live WS' : 'WS Offline'}
            {lastWsEventName ? ` · ${lastWsEventName}` : ''}
          </span>
          <span
            className="items-pill"
            data-testid="visible-items-counter"
            data-visible-total={totalVisibleItems}
          >
            {totalVisibleItems} / 149 items ({rfNodes.length} nodes, {rfEdges.length} edges)
          </span>
        </div>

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
      </header>

      <div className="studio-subbar">
        <nav className="breadcrumb-nav" aria-label="C4 hierarchy">
          <button
            type="button"
            className={nav.level === 1 ? 'c4-btn-primary' : 'c4-btn-secondary'}
            onClick={() => {
              setSelectedNode(null);
              setSelectedEdge(null);
              setNav({ level: 1 });
            }}
          >
            Level 1: Clusters
          </button>

          {nav.l1Parent && (
            <>
              <span className="breadcrumb-sep">/</span>
              <button
                type="button"
                className={nav.level === 2 ? 'c4-btn-primary' : 'c4-btn-secondary'}
                onClick={() => {
                  setSelectedNode(null);
                  setSelectedEdge(null);
                  setNav({ level: 2, l1Parent: nav.l1Parent });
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
                  setNav({ level: 2 });
                }}
              >
                Level 2: Modules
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
                onClick={() =>
                  setNav({
                    level: 3,
                    l1Parent: nav.l1Parent,
                    l2Parent: nav.l2Parent,
                  })
                }
              >
                {nav.l2Parent.label}
              </button>
            </>
          )}

          {nav.focusEntity && (
            <>
              <span className="breadcrumb-sep">/</span>
              <span className="items-pill">Focus: {nav.focusEntity.label}</span>
            </>
          )}
        </nav>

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
        </div>
      </div>

      {liveVerifyBanner && (
        <div
          className={`verification-banner ${liveVerifyBanner.passed ? 'passed' : 'failed'}`}
          data-testid="live-verification-banner"
          role="status"
        >
          <strong>
            Verification {liveVerifyBanner.passed ? 'PASSED' : 'FAILED'}
          </strong>{' '}
          — Governance: {liveVerifyBanner.governancePassed ? 'OK' : 'FAIL'} · Semantic Gate:{' '}
          {liveVerifyBanner.semanticPassed ? 'OK' : 'FAIL'} ({liveVerifyBanner.shaclViolationCount}{' '}
          SHACL violations, {liveVerifyBanner.unsatisfiedPlanCount} pending plan ops) · Behavioral
          Gate: {liveVerifyBanner.behavioralPassed ? 'OK' : 'FAIL'}
        </div>
      )}

      {layoutMeta.truncated && (
        <div className="truncation-banner" data-testid="truncation-banner" role="status">
          Capped under 150 visible items for deterministic readability — {layoutMeta.hiddenNodeCount}{' '}
          nodes and {layoutMeta.hiddenEdgeCount} edges hidden at this zoom slice. Drill down or focus
          an entity to inspect deeper details.
        </div>
      )}

      {graphError && (
        <div className="drawer-error" role="alert">
          {graphError}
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
            fitView
            onlyRenderVisibleElements={false}
            zoomOnDoubleClick={false}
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
            <Controls />
          </ReactFlow>
        </div>

        {activeDrawer === 'plan' && (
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
            onEnrich={handleEnrichSemantics}
            onCurate={handleCurateSemantics}
            onClose={() => setActiveDrawer('none')}
          />
        )}

        {activeDrawer === 'shapes' && (
          <ShaclShapesDrawer
            shapes={shapes}
            lastVerification={lastVerification}
            onInstallTemplate={handleInstallShapeTemplate}
            onRunVerify={handleRunVerify}
            onClose={() => setActiveDrawer('none')}
          />
        )}

        {activeDrawer === 'sparql' && (
          <SparqlWorkbenchDrawer
            highlightedCount={highlightedIris.size}
            onExecute={handleExecuteSparql}
            onClearHighlights={() => setHighlightedIris(new Set())}
            onClose={() => setActiveDrawer('none')}
          />
        )}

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
      </div>
    </div>
  );
}
