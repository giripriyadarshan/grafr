import type {
  C4Level,
  EnrichJobStatus,
  EnrichReport,
  EntitySourceResponse,
  FlowDirection,
  FlowGraphResponse,
  GraphSearchResponse,
  HierarchyLens,
  HierarchyResponse,
  ImpactAnalysisResponse,
  InstalledShapeReport,
  InstallShapeTemplateRequest,
  NeighborhoodResponse,
  PlanBriefResponse,
  PlanMutateRequest,
  PlanMutateResponse,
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
    return requestJson<SessionStatusResponse>('/api/v1/auth/session', {
      method: 'POST',
      body: JSON.stringify({ token }),
    });
  },

  getSession(): Promise<SessionStatusResponse> {
    return requestJson<SessionStatusResponse>('/api/v1/auth/session', {
      method: 'GET',
    });
  },

  deleteSession(): Promise<SessionStatusResponse> {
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
    const qs = include_heuristic ? '?include_heuristic=true' : '';
    return requestJson<ReconciliationPlanReport>(`/api/v1/plan${qs}`, {}, signal);
  },

  mutatePlan(req: PlanMutateRequest): Promise<PlanMutateResponse> {
    return requestJson<PlanMutateResponse>('/api/v1/plan/mutate', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  enrichSemantics(req: SemanticEnrichRequest): Promise<EnrichReport> {
    return requestJson<EnrichReport>('/api/v1/semantic/enrich', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  async startOrRunEnrichment(
    req: SemanticEnrichRequest,
  ): Promise<{ kind: 'sync'; report: EnrichReport } | { kind: 'async'; job: EnrichJobStatus }> {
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
    return requestJson<EnrichJobStatus>('/api/v1/semantic/enrich/status');
  },

  curateSemantics(req: SemanticCurateRequest): Promise<SemanticCurateResponse> {
    return requestJson<SemanticCurateResponse>('/api/v1/semantic/curate', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  getShapes(signal?: AbortSignal): Promise<ShapesListReport> {
    return requestJson<ShapesListReport>('/api/v1/shapes', {}, signal);
  },

  installShapeTemplate(req: InstallShapeTemplateRequest): Promise<InstalledShapeReport> {
    return requestJson<InstalledShapeReport>('/api/v1/shapes/template', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  runVerification(req: VerifyRunRequest = {}): Promise<VerificationReport> {
    return requestJson<VerificationReport>('/api/v1/verify/run', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  executeSparql(params: {
    query: string;
    confirm_update: boolean;
  }): Promise<SparqlResponse> {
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
    const qs = new URLSearchParams();
    qs.set('iri', params.iri);
    qs.set('context_lines', String(params.context_lines ?? 3));
    return requestJson<EntitySourceResponse>(`/api/v1/entity/source?${qs.toString()}`, {}, signal);
  },

  getPlanBrief(include_heuristic = false, signal?: AbortSignal): Promise<PlanBriefResponse> {
    const qs = new URLSearchParams();
    qs.set('include_heuristic', include_heuristic ? 'true' : 'false');
    return requestJson<PlanBriefResponse>(`/api/v1/plan/brief?${qs.toString()}`, {}, signal);
  },
};
