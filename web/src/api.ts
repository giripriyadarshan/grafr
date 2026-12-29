import { isStaticPortalMode, staticApi } from './staticApi';
import type {
  ApprovePlanDraftResponse,
  ArchitectureDiffReport,
  C4Level,
  DiscardPlanDraftResponse,
  EnrichJobStatus,
  EnrichReport,
  EntitySourceResponse,
  ExecutiveOverviewResponse,
  FlowDirection,
  FlowGraphResponse,
  GraphSearchResponse,
  HierarchyLens,
  HierarchyResponse,
  ImpactAnalysisResponse,
  InstalledShapeReport,
  InstallShapeTemplateRequest,
  NeighborhoodResponse,
  PathFinderResponse,
  PlanBriefResponse,
  PlanDraftStatusResponse,
  PlanMutateRequest,
  PlanMutateResponse,
  PlanSimulationReport,
  ReconciliationPlanReport,
  SearchScope,
  SemanticCurateRequest,
  SemanticCurateResponse,
  SemanticEnrichRequest,
  SessionStatusResponse,
  ShapesListReport,
  SparqlResponse,
  VerificationReport,
  VerifyRunRequest,
} from './types';

function readOnlyMutationError(action: string): ApiError {
  return new ApiError(403, `Read-only static portal: ${action} requires a live Grafr daemon.`);
}

export class ApiError extends Error {
  readonly status: number;

  constructor(status: number, message: string) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
  }
}

export function isAbortError(err: unknown): boolean {
  if (!err) {
    return false;
  }
  if (err instanceof Error && err.name === 'AbortError') {
    return true;
  }
  return (
    typeof err === 'object' &&
    'name' in err &&
    (err as { name?: unknown }).name === 'AbortError'
  );
}

async function requestJson<T>(
  path: string,
  init: RequestInit = {},
  signal?: AbortSignal,
): Promise<T> {
  const headers = new Headers(init.headers);
  if (init.body && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json');
  }
  const res = await fetch(path, {
    ...init,
    signal: signal ?? init.signal,
    credentials: 'same-origin',
    headers,
  });

  if (!res.ok) {
    let errMessage = `HTTP ${res.status}`;
    try {
      const data = (await res.json()) as { error?: string };
      if (data?.error) {
        errMessage = data.error;
      }
    } catch {
      // fallback to status text
      if (res.statusText) {
        errMessage = `${errMessage}: ${res.statusText}`;
      }
    }
    throw new ApiError(res.status, errMessage);
  }

  return (await res.json()) as T;
}

export function extractAndScrubLaunchToken(): string | null {
  const rawHash = window.location.hash;
  if (!rawHash || rawHash.length <= 1) {
    return null;
  }
  const params = new URLSearchParams(rawHash.slice(1));
  const token = params.get('token')?.trim() || null;
  if (!token) {
    return null;
  }
  params.delete('token');
  const remaining = params.toString();
  const cleanUrl = `${window.location.pathname}${window.location.search}${
    remaining ? `#${remaining}` : ''
  }`;
  window.history.replaceState(null, '', cleanUrl);
  return token;
}

export function buildEventsWebSocketUrl(): string {
  const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  return `${proto}//${window.location.host}/api/v1/events`;
}

export const studioApi = {
  createSession(token: string): Promise<SessionStatusResponse> {
    if (isStaticPortalMode()) {
      return Promise.resolve({ authenticated: true });
    }
    return requestJson<SessionStatusResponse>('/api/v1/auth/session', {
      method: 'POST',
      body: JSON.stringify({ token }),
    });
  },

  getSession(): Promise<SessionStatusResponse> {
    if (isStaticPortalMode()) {
      return Promise.resolve({ authenticated: true });
    }
    return requestJson<SessionStatusResponse>('/api/v1/auth/session', {
      method: 'GET',
    });
  },

  deleteSession(): Promise<SessionStatusResponse> {
    if (isStaticPortalMode()) {
      return Promise.resolve({ authenticated: false });
    }
    return requestJson<SessionStatusResponse>('/api/v1/auth/session', {
      method: 'DELETE',
    });
  },

  getHierarchy(
    params: {
      level: C4Level;
      lens: HierarchyLens;
      parent?: string;
      focus?: string;
      include_heuristic: boolean;
      include_utilities: boolean;
      include_tests?: boolean;
      include_neighbors?: boolean;
      auto_unwrap_single_root?: boolean;
    },
    signal?: AbortSignal,
  ): Promise<HierarchyResponse> {
    if (isStaticPortalMode()) {
      return staticApi.getHierarchy(params);
    }
    const qs = new URLSearchParams();
    qs.set('level', String(params.level));
    qs.set('lens', params.lens);
    if (params.parent) {
      qs.set('parent', params.parent);
    }
    if (params.focus) {
      qs.set('focus', params.focus);
    }
    if (params.include_heuristic) {
      qs.set('include_heuristic', 'true');
    }
    if (params.include_utilities) {
      qs.set('include_utilities', 'true');
    }
    if (params.include_tests) {
      qs.set('include_tests', 'true');
    }
    if (params.include_neighbors === false) {
      qs.set('include_neighbors', 'false');
    }
    if (params.auto_unwrap_single_root) {
      qs.set('auto_unwrap_single_root', 'true');
    }
    return requestJson<HierarchyResponse>(`/api/v1/graph/hierarchy?${qs.toString()}`, {}, signal);
  },

  getNeighborhood(
    params: {
      iri: string;
      hops: number;
      include_heuristic: boolean;
    },
    signal?: AbortSignal,
  ): Promise<NeighborhoodResponse> {
    if (isStaticPortalMode()) {
      return staticApi.getNeighborhood(params);
    }
    const qs = new URLSearchParams();
    qs.set('iri', params.iri);
    qs.set('hops', String(params.hops));
    if (params.include_heuristic) {
      qs.set('include_heuristic', 'true');
    }
    return requestJson<NeighborhoodResponse>(
      `/api/v1/graph/neighborhood?${qs.toString()}`,
      {},
      signal,
    );
  },

  getPlan(include_heuristic = false, signal?: AbortSignal): Promise<ReconciliationPlanReport> {
    if (isStaticPortalMode()) {
      return staticApi.getPlan(include_heuristic);
    }
    const qs = include_heuristic ? '?include_heuristic=true' : '';
    return requestJson<ReconciliationPlanReport>(`/api/v1/plan${qs}`, {}, signal);
  },

  mutatePlan(req: PlanMutateRequest): Promise<PlanMutateResponse> {
    if (isStaticPortalMode()) {
      return Promise.reject(readOnlyMutationError('Change Plan mutation'));
    }
    return requestJson<PlanMutateResponse>('/api/v1/plan/mutate', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  enrichSemantics(req: SemanticEnrichRequest): Promise<EnrichReport> {
    if (isStaticPortalMode()) {
      return Promise.reject(readOnlyMutationError('semantic enrichment'));
    }
    return requestJson<EnrichReport>('/api/v1/semantic/enrich', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  async startOrRunEnrichment(
    req: SemanticEnrichRequest,
  ): Promise<{ kind: 'sync'; report: EnrichReport } | { kind: 'async'; job: EnrichJobStatus }> {
    if (isStaticPortalMode()) {
      throw readOnlyMutationError('semantic enrichment');
    }
    const res = await fetch('/api/v1/semantic/enrich', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(req),
    });
    if (!res.ok) {
      let errMessage = `HTTP ${res.status}`;
      try {
        const data = (await res.json()) as { error?: string };
        if (data?.error) {
          errMessage = data.error;
        }
      } catch {
        if (res.statusText) {
          errMessage = `${errMessage}: ${res.statusText}`;
        }
      }
      throw new ApiError(res.status, errMessage);
    }
    if (res.status === 202) {
      return { kind: 'async', job: (await res.json()) as EnrichJobStatus };
    }
    return { kind: 'sync', report: (await res.json()) as EnrichReport };
  },

  getEnrichStatus(): Promise<EnrichJobStatus> {
    if (isStaticPortalMode()) {
      return Promise.resolve({
        running: false,
        phase: 'idle',
        current_batch: 0,
        total_batches: 0,
        entities_count: 0,
        bindings_written_so_far: 0,
      });
    }
    return requestJson<EnrichJobStatus>('/api/v1/semantic/enrich/status');
  },

  curateSemantics(req: SemanticCurateRequest): Promise<SemanticCurateResponse> {
    if (isStaticPortalMode()) {
      return Promise.reject(readOnlyMutationError('semantic curation'));
    }
    return requestJson<SemanticCurateResponse>('/api/v1/semantic/curate', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  getShapes(signal?: AbortSignal): Promise<ShapesListReport> {
    if (isStaticPortalMode()) {
      return staticApi.getShapes();
    }
    return requestJson<ShapesListReport>('/api/v1/shapes', {}, signal);
  },

  installShapeTemplate(req: InstallShapeTemplateRequest): Promise<InstalledShapeReport> {
    if (isStaticPortalMode()) {
      return Promise.reject(readOnlyMutationError('guardrail installation'));
    }
    return requestJson<InstalledShapeReport>('/api/v1/shapes/template', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  runVerification(req: VerifyRunRequest = {}): Promise<VerificationReport> {
    if (isStaticPortalMode()) {
      return Promise.reject(readOnlyMutationError('verification execution'));
    }
    return requestJson<VerificationReport>('/api/v1/verify/run', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  executeSparql(params: {
    query: string;
    confirm_update: boolean;
  }): Promise<SparqlResponse> {
    if (isStaticPortalMode()) {
      return Promise.reject(readOnlyMutationError('SPARQL workbench execution'));
    }
    return requestJson<SparqlResponse>('/api/v1/sparql', {
      method: 'POST',
      body: JSON.stringify(params),
    });
  },

  searchGraph(
    params: {
      q: string;
      scope?: SearchScope;
      limit?: number;
      include_tests?: boolean;
    },
    signal?: AbortSignal,
  ): Promise<GraphSearchResponse> {
    if (isStaticPortalMode()) {
      return staticApi.searchGraph(params);
    }
    const qs = new URLSearchParams();
    qs.set('q', params.q);
    qs.set('scope', params.scope ?? 'all');
    qs.set('limit', String(params.limit ?? 25));
    if (params.include_tests) {
      qs.set('include_tests', 'true');
    }
    return requestJson<GraphSearchResponse>(`/api/v1/graph/search?${qs.toString()}`, {}, signal);
  },

  getFlow(
    params: {
      iri: string;
      direction?: FlowDirection;
      depth?: number;
      include_heuristic?: boolean;
    },
    signal?: AbortSignal,
  ): Promise<FlowGraphResponse> {
    if (isStaticPortalMode()) {
      return staticApi.getFlow(params);
    }
    const qs = new URLSearchParams();
    qs.set('iri', params.iri);
    qs.set('direction', params.direction ?? 'both');
    qs.set('depth', String(params.depth ?? 3));
    qs.set('include_heuristic', params.include_heuristic ? 'true' : 'false');
    return requestJson<FlowGraphResponse>(`/api/v1/graph/flow?${qs.toString()}`, {}, signal);
  },

  getImpact(
    params: {
      iri: string;
      depth?: number;
      include_heuristic?: boolean;
    },
    signal?: AbortSignal,
  ): Promise<ImpactAnalysisResponse> {
    if (isStaticPortalMode()) {
      return staticApi.getImpact(params);
    }
    const qs = new URLSearchParams();
    qs.set('iri', params.iri);
    qs.set('depth', String(params.depth ?? 3));
    qs.set('include_heuristic', params.include_heuristic ? 'true' : 'false');
    return requestJson<ImpactAnalysisResponse>(`/api/v1/graph/impact?${qs.toString()}`, {}, signal);
  },

  getEntitySource(
    params: {
      iri: string;
      context_lines?: number;
    },
    signal?: AbortSignal,
  ): Promise<EntitySourceResponse> {
    if (isStaticPortalMode()) {
      return staticApi.getEntitySource(params);
    }
    const qs = new URLSearchParams();
    qs.set('iri', params.iri);
    qs.set('context_lines', String(params.context_lines ?? 3));
    return requestJson<EntitySourceResponse>(`/api/v1/entity/source?${qs.toString()}`, {}, signal);
  },

  getPlanBrief(include_heuristic = false, signal?: AbortSignal): Promise<PlanBriefResponse> {
    if (isStaticPortalMode()) {
      return staticApi.getPlanBrief();
    }
    const qs = new URLSearchParams();
    qs.set('include_heuristic', include_heuristic ? 'true' : 'false');
    return requestJson<PlanBriefResponse>(`/api/v1/plan/brief?${qs.toString()}`, {}, signal);
  },

  fetchGraphPaths(
    params: {
      from: string;
      to: string;
      max_depth?: number;
      include_heuristic?: boolean;
    },
    signal?: AbortSignal,
  ): Promise<PathFinderResponse> {
    if (isStaticPortalMode()) {
      return staticApi.fetchGraphPaths(params);
    }
    const qs = new URLSearchParams();
    qs.set('from', params.from);
    qs.set('to', params.to);
    if (params.max_depth !== undefined) {
      qs.set('max_depth', String(params.max_depth));
    }
    if (params.include_heuristic) {
      qs.set('include_heuristic', 'true');
    }
    return requestJson<PathFinderResponse>(`/api/v1/graph/paths?${qs.toString()}`, {}, signal);
  },

  fetchGraphOverview(signal?: AbortSignal): Promise<ExecutiveOverviewResponse> {
    if (isStaticPortalMode()) {
      return staticApi.fetchGraphOverview();
    }
    return requestJson<ExecutiveOverviewResponse>('/api/v1/graph/overview', {}, signal);
  },

  fetchGraphDiff(
    params: { baseline?: string; include_heuristic?: boolean } = {},
    signal?: AbortSignal,
  ): Promise<ArchitectureDiffReport> {
    if (isStaticPortalMode()) {
      return Promise.reject(readOnlyMutationError('working-tree diff'));
    }
    const qs = new URLSearchParams();
    qs.set('baseline', params.baseline ?? 'HEAD');
    qs.set('include_heuristic', params.include_heuristic ? 'true' : 'false');
    return requestJson<ArchitectureDiffReport>(
      `/api/v1/graph/diff?${qs.toString()}`,
      {},
      signal,
    );
  },

  fetchPlanDraft(
    include_heuristic = false,
    signal?: AbortSignal,
  ): Promise<PlanDraftStatusResponse> {
    if (isStaticPortalMode()) {
      return Promise.resolve({
        has_draft: false,
        draft_quad_count: 0,
        plan: {
          active: false,
          all_satisfied: true,
          structural_satisfied: true,
          include_heuristic,
          total_operations: 0,
          satisfied_count: 0,
          unsatisfied_count: 0,
          operations: [],
        },
        friendly_violations: [],
      });
    }
    const qs = new URLSearchParams();
    if (include_heuristic) {
      qs.set('include_heuristic', 'true');
    }
    const suffix = qs.toString() ? `?${qs.toString()}` : '';
    return requestJson<PlanDraftStatusResponse>(`/api/v1/plan/draft${suffix}`, {}, signal);
  },

  approvePlanDraft(replace_active = false): Promise<ApprovePlanDraftResponse> {
    if (isStaticPortalMode()) {
      return Promise.reject(readOnlyMutationError('plan draft approval'));
    }
    return requestJson<ApprovePlanDraftResponse>('/api/v1/plan/draft/approve', {
      method: 'POST',
      body: JSON.stringify({ replace_active }),
    });
  },

  discardPlanDraft(): Promise<DiscardPlanDraftResponse> {
    if (isStaticPortalMode()) {
      return Promise.reject(readOnlyMutationError('plan draft discard'));
    }
    return requestJson<DiscardPlanDraftResponse>('/api/v1/plan/draft/discard', {
      method: 'POST',
    });
  },

  simulatePlan(
    params: { source?: 'draft' | 'active'; include_heuristic?: boolean } = {},
  ): Promise<PlanSimulationReport> {
    if (isStaticPortalMode()) {
      return Promise.reject(readOnlyMutationError('plan simulation'));
    }
    return requestJson<PlanSimulationReport>('/api/v1/plan/simulate', {
      method: 'POST',
      body: JSON.stringify(params),
    });
  },
};

export const fetchGraphPaths = (
  params: { from: string; to: string; max_depth?: number; include_heuristic?: boolean },
  signal?: AbortSignal,
) => studioApi.fetchGraphPaths(params, signal);

export const fetchGraphOverview = (signal?: AbortSignal) => studioApi.fetchGraphOverview(signal);

export const fetchGraphDiff = (
  params?: { baseline?: string; include_heuristic?: boolean },
  signal?: AbortSignal,
) => studioApi.fetchGraphDiff(params, signal);

export const fetchPlanDraft = (include_heuristic?: boolean, signal?: AbortSignal) =>
  studioApi.fetchPlanDraft(include_heuristic, signal);

export const approvePlanDraft = (replace_active?: boolean) =>
  studioApi.approvePlanDraft(replace_active);

export const discardPlanDraft = () => studioApi.discardPlanDraft();

export const simulatePlan = (params?: {
  source?: 'draft' | 'active';
  include_heuristic?: boolean;
}) => studioApi.simulatePlan(params);
