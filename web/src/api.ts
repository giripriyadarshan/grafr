import type {
  C4Level,
  EnrichReport,
  HierarchyLens,
  HierarchyResponse,
  InstalledShapeReport,
  InstallShapeTemplateRequest,
  NeighborhoodResponse,
  PlanMutateRequest,
  PlanMutateResponse,
  ReconciliationPlanReport,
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

async function requestJson<T>(path: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers);
  if (init.body && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json');
  }
  const res = await fetch(path, {
    ...init,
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

  getHierarchy(params: {
    level: C4Level;
    lens: HierarchyLens;
    parent?: string;
    focus?: string;
    include_heuristic: boolean;
    include_utilities: boolean;
  }): Promise<HierarchyResponse> {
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
    return requestJson<HierarchyResponse>(`/api/v1/graph/hierarchy?${qs.toString()}`);
  },

  getNeighborhood(params: {
    iri: string;
    hops: number;
    include_heuristic: boolean;
  }): Promise<NeighborhoodResponse> {
    const qs = new URLSearchParams();
    qs.set('iri', params.iri);
    qs.set('hops', String(params.hops));
    if (params.include_heuristic) {
      qs.set('include_heuristic', 'true');
    }
    return requestJson<NeighborhoodResponse>(`/api/v1/graph/neighborhood?${qs.toString()}`);
  },

  getPlan(include_heuristic = false): Promise<ReconciliationPlanReport> {
    const qs = include_heuristic ? '?include_heuristic=true' : '';
    return requestJson<ReconciliationPlanReport>(`/api/v1/plan${qs}`);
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

  curateSemantics(req: SemanticCurateRequest): Promise<SemanticCurateResponse> {
    return requestJson<SemanticCurateResponse>('/api/v1/semantic/curate', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  },

  getShapes(): Promise<ShapesListReport> {
    return requestJson<ShapesListReport>('/api/v1/shapes');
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
};
