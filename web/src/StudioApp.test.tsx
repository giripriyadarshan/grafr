import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { studioApi } from './api';
import {
  clearLayoutPositionCache,
  computeDeterministicC4Layout,
  computeDeterministicFlowLayout,
  estimateC4NodeHeight,
  getLayoutRunCount,
} from './layout';
import { StudioApp } from './StudioApp';
import type {
  ArchitectureDiffReport,
  EnrichReport,
  EntitySourceResponse,
  ExecutiveOverviewResponse,
  FlowGraphResponse,
  GraphSearchResponse,
  HealthBadge,
  HierarchyResponse,
  ImpactAnalysisResponse,
  InstallShapeTemplateRequest,
  NeighborhoodResponse,
  PathFinderResponse,
  PlanBriefResponse,
  PlanDraftStatusResponse,
  PlanMutateRequest,
  PlanSimulationReport,
  ReconciliationPlanReport,
  SemanticCurateRequest,
  SemanticEnrichRequest,
  ShapesListReport,
  SparqlResponse,
  StaticPortalSnapshot,
  VerificationReport,
} from './types';

export class FakeWebSocket {
  static instances: FakeWebSocket[] = [];
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSING = 2;
  static readonly CLOSED = 3;

  readonly url: string;
  readyState = FakeWebSocket.CONNECTING;
  onopen: ((ev: Event) => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  onclose: ((ev: CloseEvent) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;

  constructor(url: string | URL) {
    this.url = String(url);
    FakeWebSocket.instances.push(this);
    queueMicrotask(() => {
      if (this.readyState === FakeWebSocket.CONNECTING) {
        this.readyState = FakeWebSocket.OPEN;
        this.onopen?.(new Event('open'));
      }
    });
  }

  emitServerEvent(event: string, sequence: number, payload: Record<string, unknown> = {}) {
    this.onmessage?.(
      new MessageEvent('message', {
        data: JSON.stringify({ event, sequence, payload }),
      }),
    );
  }

  send(_data: string) {}

  close() {
    this.readyState = FakeWebSocket.CLOSED;
    this.onclose?.(new CloseEvent('close'));
  }
}

export function emptyPlan(): ReconciliationPlanReport {
  return {
    active: false,
    all_satisfied: true,
    include_heuristic: false,
    total_operations: 0,
    satisfied_count: 0,
    unsatisfied_count: 0,
    unsatisfied_operations: [],
    satisfied_operations: [],
    intent_specs: [],
    affected_callers: [],
    domain_concepts: [],
    architectural_invariants: [],
  };
}

export function defaultShapes(): ShapesListReport {
  return {
    files: [],
    builtin_templates: [
      {
        id: 'no-circular-modules',
        summary: 'Forbid circular module dependencies across Resolved Structural Relations',
      },
      {
        id: 'forbid-dependency',
        summary: 'Forbid dependencies from Layer A to Layer B or External Package X',
      },
      {
        id: 'require-endpoint-concept',
        summary: 'Require every public Endpoint to have a Curated Domain Concept binding',
      },
    ],
  };
}

export function sampleLevel1Hierarchy(): HierarchyResponse {
  return {
    level: 1,
    lens: 'domain',
    include_heuristic: false,
    include_utilities: false,
    total_visible_items: 3,
    truncated: false,
    hidden_node_count: 0,
    hidden_edge_count: 0,
    filtered_utility_count: 1,
    nodes: [
      {
        id: 'urn:grafr:concept:orders',
        kind: 'domain_concept',
        label: 'Order Management',
        drilldown_parent: 'urn:grafr:concept:orders',
        in_parent_scope: true,
        curation_state: 'curated',
        member_module_count: 2,
        member_entity_count: 4,
        badges: ['curated', 'drifted'],
      },
      {
        id: 'urn:grafr:concept:checkout',
        kind: 'domain_concept',
        label: 'Web Checkout',
        drilldown_parent: 'urn:grafr:concept:checkout',
        in_parent_scope: true,
        curation_state: 'inferred',
        member_module_count: 1,
        member_entity_count: 2,
        badges: ['inferred'],
      },
    ],
    edges: [
      {
        id: 'edge:communicates_via:urn:grafr:concept:checkout->urn:grafr:concept:orders',
        source: 'urn:grafr:concept:checkout',
        target: 'urn:grafr:concept:orders',
        kind: 'communicates_via',
        confidence: 'resolved',
        weight: 1,
        contract_keys: ['http:POST /api/orders'],
      },
    ],
  };
}

describe('Grafr Visual Graph Studio (Secondary Seam)', () => {
  const originalWebSocket = globalThis.WebSocket;

  beforeEach(() => {
    FakeWebSocket.instances = [];
    globalThis.WebSocket = FakeWebSocket as unknown as typeof WebSocket;
    window.localStorage.clear();
    window.history.replaceState(null, '', '/?mode=architect');
  });

  afterEach(() => {
    vi.restoreAllMocks();
    window.localStorage.clear();
    globalThis.WebSocket = originalWebSocket;
  });

  it('bootstraps #token=... into an HttpOnly cookie session, scrubs window.location.hash, and connects WS /api/v1/events', async () => {
    window.history.replaceState(null, '', '/?mode=architect#token=secret-daemon-token-99');

    const fetchCalls: Array<{ url: string; init?: RequestInit }> = [];
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      fetchCalls.push({ url, init });

      if (url === '/api/v1/auth/session' && init?.method === 'POST') {
        return new Response(
          JSON.stringify({
            authenticated: true,
            worktree: '/tmp/demo-repo',
            port: 7878,
            pid: 4242,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);

    // Hash token must be scrubbed immediately so the secret never lingers in the address bar.
    await waitFor(() => {
      expect(window.location.hash).toBe('');
    });

    const sessionCall = fetchCalls.find(
      (c) => c.url === '/api/v1/auth/session' && c.init?.method === 'POST',
    );
    expect(sessionCall).toBeDefined();
    expect(sessionCall?.init?.credentials).toBe('same-origin');
    expect(JSON.parse(String(sessionCall?.init?.body))).toEqual({
      token: 'secret-daemon-token-99',
    });

    await waitFor(() => {
      expect(screen.getByText('/tmp/demo-repo')).toBeInTheDocument();
    });

    expect(FakeWebSocket.instances).toHaveLength(1);
    expect(FakeWebSocket.instances[0].url).toMatch(/^ws:\/\/.+\/api\/v1\/events$/);
  });

  it('reuses existing cookie session via GET /api/v1/auth/session on page reload without #token fragment', async () => {
    window.history.replaceState(null, '', '/?mode=architect');

    const fetchCalls: Array<{ url: string; method: string }> = [];
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = init?.method ?? 'GET';
      fetchCalls.push({ url, method });

      if (url === '/api/v1/auth/session' && method === 'GET') {
        return new Response(
          JSON.stringify({
            authenticated: true,
            worktree: '/tmp/reloaded-worktree',
            port: 7879,
            pid: 9999,
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);

    await waitFor(() => {
      expect(screen.getByText('/tmp/reloaded-worktree')).toBeInTheDocument();
    });

    expect(fetchCalls.some((c) => c.url === '/api/v1/auth/session' && c.method === 'GET')).toBe(
      true,
    );
    expect(fetchCalls.some((c) => c.url === '/api/v1/auth/session' && c.method === 'POST')).toBe(
      false,
    );
    await waitFor(() => {
      expect(FakeWebSocket.instances).toHaveLength(1);
    });
  });

  it('drills down Level 1 -> Level 2 -> Level 3 with ELK layout, breadcrumbs, 1-2 hop neighborhood inspector, focus, badges, and <150 item cap', async () => {
    const user = userEvent.setup();

    const l1 = sampleLevel1Hierarchy();
    l1.nodes[0].badges = ['curated', 'pending_change', 'drifted', 'gate_failed'];

    const l2: HierarchyResponse = {
      level: 2,
      lens: 'domain',
      parent: 'urn:grafr:concept:orders',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 3,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 1,
      nodes: [
        {
          id: 'urn:grafr:entity:src/api/mod.rs',
          kind: 'module',
          entity_kind: 'Module',
          label: 'src/api/mod.rs',
          drilldown_parent: 'urn:grafr:entity:src/api/mod.rs',
          in_parent_scope: true,
          repo_path: 'src/api/mod.rs',
          language: 'rust',
          member_module_count: 1,
          member_entity_count: 3,
          architectural_roles: ['HttpHandler'],
          badges: ['curated', 'gate_failed'],
        },
        {
          id: 'urn:grafr:ext:cargo:axum',
          kind: 'external_package',
          entity_kind: 'ExternalSymbol',
          label: 'cargo:axum',
          in_parent_scope: false,
          language: 'cargo',
          member_module_count: 0,
          member_entity_count: 2,
          badges: [],
        },
      ],
      edges: [
        {
          id: 'edge:depends_on:src/api/mod.rs->cargo:axum',
          source: 'urn:grafr:entity:src/api/mod.rs',
          target: 'urn:grafr:ext:cargo:axum',
          kind: 'depends_on',
          confidence: 'resolved',
          weight: 2,
        },
      ],
    };

    // Build a realistic server-truncated L3 payload (70 nodes + 69 edges = 139 items < 150, truncated: true, hidden_node_count: 42)
    const extraNodes = Array.from({ length: 69 }, (_, idx) => ({
      id: `urn:grafr:entity:src/api/mod.rs#helper_${idx}`,
      kind: 'callable',
      entity_kind: 'Callable',
      label: `helper_${idx}`,
      in_parent_scope: true,
      repo_path: 'src/api/mod.rs',
      language: 'rust',
      member_module_count: 0,
      member_entity_count: 0,
      badges: [] as HealthBadge[],
    }));
    const extraEdges = Array.from({ length: 68 }, (_, idx) => ({
      id: `edge:calls:helper_${idx}->helper_${idx + 1}`,
      source: `urn:grafr:entity:src/api/mod.rs#helper_${idx}`,
      target: `urn:grafr:entity:src/api/mod.rs#helper_${idx + 1}`,
      kind: 'calls',
      confidence: 'resolved',
      weight: 1,
    }));

    const l3: HierarchyResponse = {
      level: 3,
      lens: 'domain',
      parent: 'urn:grafr:entity:src/api/mod.rs',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 149,
      truncated: true,
      hidden_node_count: 42,
      hidden_edge_count: 58,
      filtered_utility_count: 2,
      nodes: [
        {
          id: 'urn:grafr:entity:src/api/mod.rs#create_order',
          kind: 'endpoint',
          entity_kind: 'Endpoint',
          label: 'create_order',
          in_parent_scope: true,
          repo_path: 'src/api/mod.rs',
          language: 'rust',
          signature: 'pub async fn create_order(order_id: &str) -> bool',
          interface_fingerprint: 'blake3:fp123',
          member_module_count: 0,
          member_entity_count: 0,
          architectural_roles: ['HttpHandler'],
          badges: ['curated', 'pending_change', 'drifted', 'gate_failed'],
        },
        ...extraNodes,
      ],
      edges: extraEdges,
    };

    const neighborhood1: NeighborhoodResponse = {
      iri: 'urn:grafr:entity:src/api/mod.rs#create_order',
      resolved_target_kind: 'code_entity',
      hops: 1,
      include_heuristic: false,
      seed_entities: ['urn:grafr:entity:src/api/mod.rs#create_order'],
      entities: [
        {
          entity_iri: 'urn:grafr:entity:src/api/mod.rs#create_order',
          entity_kind: 'Endpoint',
          repo_path: 'src/api/mod.rs',
          qualified_name: 'create_order',
          language: 'rust',
          visibility: 'pub',
          signature: 'pub async fn create_order(order_id: &str) -> bool',
          interface_fingerprint: 'blake3:fp123',
          architectural_roles: ['HttpHandler'],
          contract_keys: ['http:POST /api/orders'],
          semantic_bindings: [
            {
              binding_iri: 'urn:grafr:binding:b1',
              concept_iri: 'urn:grafr:concept:orders',
              concept_pref_label: 'Order Management',
              curation_state: 'curated',
              drift_state: 'drifted',
              interface_fingerprint: 'blake3:old',
            },
          ],
          badges: ['curated', 'drifted'],
        },
      ],
      external_symbols: [],
      relations: [],
      contract_links: [
        {
          source_iri: 'urn:grafr:entity:web/client.ts#submitOrder',
          target_iri: 'urn:grafr:entity:src/api/mod.rs#create_order',
          shared_contract_keys: ['http:POST /api/orders'],
        },
      ],
      inbound_callers: [],
      domain_concepts: [],
      active_change_operations: [],
      shacl_violations: [
        {
          focus_node: 'urn:grafr:entity:src/api/mod.rs#create_order',
          constraint_component: 'SPARQLConstraintComponent',
          severity: 'Violation',
          message: 'Forbidden dependency on billing layer',
        },
      ],
      badges_by_iri: {},
    };

    const requestedUrls: string[] = [];
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      requestedUrls.push(url);

      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/c4-repo', port: 7878, pid: 100 }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        const parsed = new URL(url, 'http://127.0.0.1:7878');
        const level = parsed.searchParams.get('level');
        const focus = parsed.searchParams.get('focus');
        if (level === '2') {
          return new Response(JSON.stringify(l2), { status: 200 });
        }
        if (level === '3') {
          return new Response(
            JSON.stringify({
              ...l3,
              focus: focus ?? undefined,
            }),
            { status: 200 },
          );
        }
        return new Response(JSON.stringify(l1), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/neighborhood')) {
        const parsed = new URL(url, 'http://127.0.0.1:7878');
        const hops = Number(parsed.searchParams.get('hops') ?? '1');
        return new Response(JSON.stringify({ ...neighborhood1, hops }), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);

    // Level 1 nodes & all 5 canonical health badges render inside the React Flow canvas
    const ordersNode = await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    expect(within(ordersNode).getByText('Order Management')).toBeInTheDocument();
    expect(ordersNode.querySelector('[data-badge="curated"]')).toBeInTheDocument();
    expect(ordersNode.querySelector('[data-badge="pending_change"]')).toBeInTheDocument();
    expect(ordersNode.querySelector('[data-badge="drifted"]')).toBeInTheDocument();
    expect(ordersNode.querySelector('[data-badge="gate_failed"]')).toBeInTheDocument();

    const checkoutNode = screen.getByTestId('c4-node-urn:grafr:concept:checkout');
    expect(checkoutNode.querySelector('[data-badge="inferred"]')).toBeInTheDocument();

    // Drill down from Level 1 cluster -> Level 2 scoped to urn:grafr:concept:orders
    await user.click(within(ordersNode).getByRole('button', { name: /drill down/i }));

    const apiModuleNode = await screen.findByTestId('c4-node-urn:grafr:entity:src/api/mod.rs');
    expect(within(apiModuleNode).getByText('src/api/mod.rs')).toBeInTheDocument();
    expect(screen.getByTestId('c4-node-urn:grafr:ext:cargo:axum')).toBeInTheDocument();
    expect(
      requestedUrls.some(
        (u) =>
          u.includes('/api/v1/graph/hierarchy') &&
          u.includes('level=2') &&
          u.includes('parent=urn%3Agrafr%3Aconcept%3Aorders'),
      ),
    ).toBe(true);

    // Breadcrumb displays Level 1 root + Order Management
    const breadcrumbNav = screen.getByRole('navigation', { name: /c4 hierarchy/i });
    expect(within(breadcrumbNav).getByText('Order Management')).toBeInTheDocument();

    // Drill down from Level 2 module -> Level 3 scoped to urn:grafr:entity:src/api/mod.rs
    await user.click(within(apiModuleNode).getByRole('button', { name: /drill down/i }));

    const endpointNode = await screen.findByTestId(
      'c4-node-urn:grafr:entity:src/api/mod.rs#create_order',
    );
    expect(within(endpointNode).getByText('create_order')).toBeInTheDocument();

    // Truncation banner is displayed & visible items strictly < 150 even when oversized payload arrives!
    expect(screen.getByTestId('truncation-banner')).toHaveTextContent(/42/);
    const visibleCountEl = screen.getByTestId('visible-items-counter');
    const renderedTotal = Number(visibleCountEl.getAttribute('data-visible-total'));
    expect(renderedTotal).toBeGreaterThan(0);
    expect(renderedTotal).toBeLessThan(150);

    // Inspect Level 3 entity -> fetches 1-hop neighborhood, allows 2-hop switch & Focus 2-Hop Canvas
    await user.click(within(endpointNode).getByRole('button', { name: /inspect/i }));

    const inspector = await screen.findByTestId('neighborhood-inspector');
    expect(within(inspector).getByText(/Forbidden dependency on billing layer/i)).toBeInTheDocument();
    expect(within(inspector).getByText(/http:POST \/api\/orders/i)).toBeInTheDocument();

    await user.click(within(inspector).getByRole('button', { name: /2 hops/i }));
    await waitFor(() => {
      expect(
        requestedUrls.some(
          (u) => u.includes('/api/v1/graph/neighborhood') && u.includes('hops=2'),
        ),
      ).toBe(true);
    });

    await user.click(within(inspector).getByRole('button', { name: /focus canvas/i }));
    await waitFor(() => {
      expect(
        requestedUrls.some(
          (u) =>
            u.includes('/api/v1/graph/hierarchy') &&
            u.includes('level=3') &&
            u.includes('focus=urn%3Agrafr%3Aentity%3Asrc%2Fapi%2Fmod.rs%23create_order'),
        ),
      ).toBe(true);
    });

    // Click Level 1 root breadcrumb to jump cleanly back to Level 1
    await user.click(within(breadcrumbNav).getByRole('button', { name: /level 1/i }));
    expect(await screen.findByTestId('c4-node-urn:grafr:concept:orders')).toBeInTheDocument();
  });

  it('switches Domain / Role / Contract lenses and toggles Heuristic relations (dashed edges) and Utilities', async () => {
    const user = userEvent.setup();
    const requestedUrls: string[] = [];

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      requestedUrls.push(url);

      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/lenses-repo', port: 7878, pid: 1 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        const parsed = new URL(url, 'http://127.0.0.1:7878');
        const lens = (parsed.searchParams.get('lens') ?? 'domain') as 'domain' | 'role' | 'contract';
        const includeHeuristic = parsed.searchParams.get('include_heuristic') === 'true';
        const includeUtilities = parsed.searchParams.get('include_utilities') === 'true';

        if (lens === 'role') {
          const roleResp: HierarchyResponse = {
            level: 1,
            lens: 'role',
            include_heuristic: includeHeuristic,
            include_utilities: includeUtilities,
            total_visible_items: 2,
            truncated: false,
            hidden_node_count: 0,
            hidden_edge_count: 0,
            filtered_utility_count: includeUtilities ? 0 : 1,
            nodes: [
              {
                id: 'urn:grafr:cluster:role:HttpHandler',
                kind: 'role_cluster',
                label: 'HttpHandler',
                drilldown_parent: 'urn:grafr:cluster:role:HttpHandler',
                in_parent_scope: true,
                member_module_count: 1,
                member_entity_count: 2,
                badges: ['curated'],
              },
              ...(includeUtilities
                ? [
                    {
                      id: 'urn:grafr:cluster:role:Utility',
                      kind: 'role_cluster',
                      label: 'TelemetryUtility',
                      drilldown_parent: 'urn:grafr:cluster:role:Utility',
                      in_parent_scope: true,
                      member_module_count: 1,
                      member_entity_count: 1,
                      badges: [],
                    },
                  ]
                : []),
            ],
            edges: includeHeuristic
              ? [
                  {
                    id: 'edge:depends_on:heuristic:HttpHandler->Utility',
                    source: 'urn:grafr:cluster:role:HttpHandler',
                    target: includeUtilities
                      ? 'urn:grafr:cluster:role:Utility'
                      : 'urn:grafr:cluster:role:HttpHandler',
                    kind: 'depends_on',
                    confidence: 'heuristic',
                    weight: 1,
                  },
                ]
              : [],
          };
          return new Response(JSON.stringify(roleResp), { status: 200 });
        }

        if (lens === 'contract') {
          const contractResp: HierarchyResponse = {
            level: 1,
            lens: 'contract',
            include_heuristic: includeHeuristic,
            include_utilities: includeUtilities,
            total_visible_items: 1,
            truncated: false,
            hidden_node_count: 0,
            hidden_edge_count: 0,
            filtered_utility_count: 0,
            nodes: [
              {
                id: 'urn:grafr:cluster:boundary:web',
                kind: 'contract_boundary',
                label: 'Boundary (web)',
                drilldown_parent: 'urn:grafr:cluster:boundary:web',
                in_parent_scope: true,
                member_module_count: 1,
                member_entity_count: 1,
                contract_keys: ['http:POST /api/orders'],
                badges: [],
              },
            ],
            edges: [],
          };
          return new Response(JSON.stringify(contractResp), { status: 200 });
        }

        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    const { container } = render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:concept:orders');

    // Switch to Architectural Role / Layer lens
    await user.click(screen.getByRole('button', { name: /role \/ layer/i }));
    expect(
      await screen.findByTestId('c4-node-urn:grafr:cluster:role:HttpHandler'),
    ).toBeInTheDocument();

    // Toggle Include Utilities (off by default -> on)
    const utilitiesCheckbox = screen.getByRole('checkbox', { name: /include utilities/i });
    expect(utilitiesCheckbox).not.toBeChecked();
    await user.click(utilitiesCheckbox);
    expect(utilitiesCheckbox).toBeChecked();
    expect(await screen.findByTestId('c4-node-urn:grafr:cluster:role:Utility')).toBeInTheDocument();

    // Toggle Include Heuristic Relations (off by default -> on, renders dashed heuristic edge)
    const heuristicCheckbox = screen.getByRole('checkbox', {
      name: /include heuristic relations/i,
    });
    expect(heuristicCheckbox).not.toBeChecked();
    await user.click(heuristicCheckbox);
    expect(heuristicCheckbox).toBeChecked();

    await waitFor(() => {
      expect(
        requestedUrls.some(
          (u) =>
            u.includes('lens=role') &&
            u.includes('include_utilities=true') &&
            u.includes('include_heuristic=true'),
        ),
      ).toBe(true);
      const edgePath = container.querySelector('.react-flow__edge-path');
      expect(edgePath).not.toBeNull();
      expect(edgePath?.getAttribute('style') ?? '').toContain('stroke-dasharray: 6 4');
    });

    // Switch to Cross-Language Contract Link lens
    await user.click(screen.getByRole('button', { name: /contract link/i }));
    expect(
      await screen.findByTestId('c4-node-urn:grafr:cluster:boundary:web'),
    ).toBeInTheDocument();
  });

  it('authors Change Plan operations (RequireEntity, RequireRelation, ForbidRelation, IntentSpec, Bind, Remove, Verify, Complete) via POST /api/v1/plan/mutate', async () => {
    const user = userEvent.setup();
    const mutations: PlanMutateRequest[] = [];
    let verifyRuns = 0;
    let currentPlan: ReconciliationPlanReport = emptyPlan();

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = init?.method ?? 'GET';

      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/plan-repo', port: 7878, pid: 2 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan') && method === 'GET') {
        return new Response(JSON.stringify(currentPlan), { status: 200 });
      }
      if (url === '/api/v1/plan/mutate' && method === 'POST') {
        const body = JSON.parse(String(init?.body)) as PlanMutateRequest;
        mutations.push(body);

        if (body.action === 'require_entity') {
          currentPlan = {
            ...currentPlan,
            active: true,
            all_satisfied: false,
            total_operations: 1,
            unsatisfied_count: 1,
            unsatisfied_operations: [
              {
                operation_iri: 'urn:grafr:plan:op_req_ent_1',
                kind: 'require_entity',
                satisfied: false,
                message: 'Required Callable PaymentGateway::charge not yet realized',
                entity_kind: body.entity_kind,
                repo_path: body.repo_path,
                qualified_name: body.qualified_name,
                bound_concept: body.bound_concept,
                intent_prompt: body.intent_prompt,
              },
            ],
          };
        } else if (body.action === 'require_relation') {
          currentPlan = {
            ...currentPlan,
            total_operations: currentPlan.total_operations + 1,
            unsatisfied_count: currentPlan.unsatisfied_count + 1,
            unsatisfied_operations: [
              ...currentPlan.unsatisfied_operations,
              {
                operation_iri: 'urn:grafr:plan:op_req_rel_1',
                kind: 'require_relation',
                satisfied: false,
                message: `Require ${body.relation_kind ?? 'dependsOn'} from ${body.source} to ${body.target}`,
                relation_source: body.source,
                relation_target: body.target,
                relation_kind: body.relation_kind,
              },
            ],
          };
        } else if (body.action === 'forbid_relation') {
          currentPlan = {
            ...currentPlan,
            total_operations: currentPlan.total_operations + 1,
            unsatisfied_count: currentPlan.unsatisfied_count + 1,
            unsatisfied_operations: [
              ...currentPlan.unsatisfied_operations,
              {
                operation_iri: 'urn:grafr:plan:op_forbid_rel_1',
                kind: 'forbid_relation',
                satisfied: false,
                message: `Forbid ${body.relation_kind ?? 'dependsOn'} from ${body.source} to ${body.target}`,
                relation_source: body.source,
                relation_target: body.target,
                relation_kind: body.relation_kind,
              },
            ],
          };
        } else if (body.action === 'intent_spec') {
          const specOp = {
            operation_iri: 'urn:grafr:plan:op_intent_1',
            kind: 'intent_spec' as const,
            satisfied: true,
            message: body.intent_prompt,
            target_entity: body.target_entity,
            bound_concept: body.bound_concept,
            intent_prompt: body.intent_prompt,
          };
          currentPlan = {
            ...currentPlan,
            total_operations: currentPlan.total_operations + 1,
            satisfied_count: currentPlan.satisfied_count + 1,
            satisfied_operations: [...currentPlan.satisfied_operations, specOp],
            intent_specs: [...currentPlan.intent_specs, specOp],
          };
        } else if (body.action === 'bind') {
          currentPlan = {
            ...currentPlan,
            unsatisfied_operations: currentPlan.unsatisfied_operations.map((op) =>
              op.operation_iri === body.operation_iri
                ? { ...op, realized_by: body.realized_entity_iri, satisfied: true }
                : op,
            ),
          };
        } else if (body.action === 'remove') {
          currentPlan = {
            ...currentPlan,
            unsatisfied_operations: currentPlan.unsatisfied_operations.filter(
              (op) => op.operation_iri !== body.operation_iri,
            ),
            total_operations: Math.max(0, currentPlan.total_operations - 1),
          };
        } else if (body.action === 'complete') {
          currentPlan = emptyPlan();
        }

        return new Response(
          JSON.stringify({
            outcome: { result: 'ok', operation_iri: 'urn:grafr:plan:op_req_ent_1' },
            plan: currentPlan,
          }),
          { status: 200 },
        );
      }
      if (url === '/api/v1/verify/run' && method === 'POST') {
        verifyRuns += 1;
        const report: VerificationReport = {
          passed: true,
          worktree: '/tmp/plan-repo',
          baseline: 'HEAD',
          include_heuristic: false,
          governance: {
            passed: true,
            baseline: 'HEAD',
            allow_governance_edits: true,
            authorized_realized_by_count: 1,
            violations: [],
          },
          semantic_gate: {
            passed: true,
            skipped: false,
            shapes_files: [],
            include_heuristic: false,
            filtered_heuristic_relations: 0,
            change_plan_operations: currentPlan.total_operations,
            unsatisfied_plan_operations: [],
            violations: [],
          },
          behavioral_gate: {
            passed: true,
            skipped: false,
            trusted: true,
            trust_status: 'trusted',
            configured_commands: 0,
            results: [],
          },
        };
        return new Response(JSON.stringify(report), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:concept:orders');

    // Open Change Plan Drawer
    await user.click(screen.getByRole('button', { name: /change plan/i }));
    const drawer = await screen.findByTestId('change-plan-drawer');

    // 1. Add RequireEntity
    await user.selectOptions(within(drawer).getByLabelText(/entity kind/i), 'Callable');
    await user.type(within(drawer).getByLabelText(/repo path/i), 'src/payments/gateway.rs');
    await user.type(within(drawer).getByLabelText(/qualified name/i), 'PaymentGateway::charge');
    await user.type(within(drawer).getByLabelText(/domain concept/i), 'urn:grafr:concept:orders');
    await user.type(within(drawer).getByLabelText(/entity intent/i), 'Charge payment gateway');
    await user.click(within(drawer).getByRole('button', { name: /add requireentity/i }));

    await waitFor(() => {
      expect(mutations[0]).toEqual({
        action: 'require_entity',
        entity_kind: 'Callable',
        repo_path: 'src/payments/gateway.rs',
        qualified_name: 'PaymentGateway::charge',
        bound_concept: 'urn:grafr:concept:orders',
        intent_prompt: 'Charge payment gateway',
      });
    });
    expect(within(drawer).getByText(/PaymentGateway::charge/)).toBeInTheDocument();

    // 2. Add RequireRelation
    await user.type(
      within(drawer).getByLabelText(/relation source/i),
      'urn:grafr:entity:src/api/mod.rs#create_order',
    );
    await user.type(
      within(drawer).getByLabelText(/relation target/i),
      'urn:grafr:plan:op_req_ent_1',
    );
    await user.selectOptions(within(drawer).getByLabelText(/relation kind/i), 'calls');
    await user.click(within(drawer).getByRole('button', { name: /add requirerelation/i }));

    await waitFor(() => {
      expect(mutations[1]).toEqual({
        action: 'require_relation',
        source: 'urn:grafr:entity:src/api/mod.rs#create_order',
        target: 'urn:grafr:plan:op_req_ent_1',
        relation_kind: 'calls',
      });
    });

    // 3. Add ForbidRelation
    await user.clear(within(drawer).getByLabelText(/relation source/i));
    await user.type(within(drawer).getByLabelText(/relation source/i), 'src/api/mod.rs');
    await user.clear(within(drawer).getByLabelText(/relation target/i));
    await user.type(within(drawer).getByLabelText(/relation target/i), 'src/legacy.rs');
    await user.click(within(drawer).getByRole('button', { name: /add forbidrelation/i }));

    await waitFor(() => {
      expect(mutations[2]).toEqual({
        action: 'forbid_relation',
        source: 'src/api/mod.rs',
        target: 'src/legacy.rs',
        relation_kind: 'calls',
      });
    });

    // 4. Attach IntentSpec
    await user.type(
      within(drawer).getByLabelText(/intent target/i),
      'urn:grafr:plan:op_req_ent_1',
    );
    await user.type(
      within(drawer).getByLabelText(/intent prompt/i),
      'Reject negative cent amounts deterministically',
    );
    await user.click(within(drawer).getByRole('button', { name: /attach intentspec/i }));

    await waitFor(() => {
      expect(mutations[3]).toEqual({
        action: 'intent_spec',
        target_entity: 'urn:grafr:plan:op_req_ent_1',
        intent_prompt: 'Reject negative cent amounts deterministically',
      });
    });

    // 5. Bind RequireEntity (`realized_by`)
    await user.type(
      within(drawer).getByLabelText(/realized entity iri for urn:grafr:plan:op_req_ent_1/i),
      'urn:grafr:entity:src/payments/gateway.rs#PaymentGateway::charge',
    );
    await user.click(
      within(drawer).getByRole('button', { name: /bind urn:grafr:plan:op_req_ent_1/i }),
    );
    await waitFor(() => {
      expect(mutations[4]).toEqual({
        action: 'bind',
        operation_iri: 'urn:grafr:plan:op_req_ent_1',
        realized_entity_iri: 'urn:grafr:entity:src/payments/gateway.rs#PaymentGateway::charge',
      });
    });

    // 6. Remove an individual operation (`urn:grafr:plan:op_forbid_rel_1`)
    await user.click(
      within(drawer).getByRole('button', { name: /remove urn:grafr:plan:op_forbid_rel_1/i }),
    );
    await waitFor(() => {
      expect(mutations[5]).toEqual({
        action: 'remove',
        operation_iri: 'urn:grafr:plan:op_forbid_rel_1',
      });
    });

    // 7. Run Verification & Complete Plan
    await user.click(within(drawer).getByRole('button', { name: /verify plan/i }));
    await waitFor(() => {
      expect(verifyRuns).toBe(1);
    });

    await user.click(within(drawer).getByRole('button', { name: /complete plan/i }));
    await waitFor(() => {
      expect(mutations[6]).toEqual({
        action: 'complete',
        force: false,
        include_heuristic: false,
      });
    });
  });

  it('runs dry-run & live semantic enrichment and executes Promote, Reject, and Merge curation actions', async () => {
    const user = userEvent.setup();
    const enrichCalls: SemanticEnrichRequest[] = [];
    const curateCalls: SemanticCurateRequest[] = [];

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = init?.method ?? 'GET';

      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/sem-repo', port: 7878, pid: 3 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      if (url === '/api/v1/semantic/enrich' && method === 'POST') {
        const body = JSON.parse(String(init?.body)) as SemanticEnrichRequest;
        enrichCalls.push(body);
        const report: EnrichReport = {
          dry_run: body.dry_run,
          provider: 'openai',
          model: 'gpt-4o-mini',
          endpoint: 'https://api.openai.com/v1',
          credential_configured: true,
          entities_count: 14,
          existing_concepts_count: 2,
          proposed_concepts_written: body.dry_run ? 0 : 3,
          proposed_bindings_written: body.dry_run ? 0 : 9,
          skipped_curated_concepts: 1,
          skipped_curated_bindings: 2,
          usage: { input_tokens: 1800, output_tokens: 450, total_tokens: 2250 },
          estimated_cost_usd: 0.0014,
        };
        return new Response(JSON.stringify(report), { status: 200 });
      }
      if (url === '/api/v1/semantic/curate' && method === 'POST') {
        const body = JSON.parse(String(init?.body)) as SemanticCurateRequest;
        curateCalls.push(body);
        return new Response(
          JSON.stringify({
            action: body.action,
            promoted_concepts: body.action === 'promote' ? body.targets : [],
            rejected_concepts: body.action === 'reject' ? body.targets : [],
            target_concept: body.action === 'merge' ? body.target_concept_iri : undefined,
          }),
          { status: 200 },
        );
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:concept:checkout');

    await user.click(screen.getByRole('button', { name: /semantic & curation/i }));
    const drawer = await screen.findByTestId('semantic-curation-drawer');

    // 1. Dry-run cost/token estimate
    await user.click(within(drawer).getByRole('button', { name: /estimate tokens & cost/i }));
    await waitFor(() => {
      expect(enrichCalls[0]).toMatchObject({ dry_run: true });
    });
    expect(within(drawer).getByText(/2250/)).toBeInTheDocument();
    expect(within(drawer).getByText(/\$0\.0014/)).toBeInTheDocument();

    // 2. Live enrichment
    await user.click(within(drawer).getByRole('button', { name: /run live enrichment/i }));
    await waitFor(() => {
      expect(enrichCalls[1]).toMatchObject({ dry_run: false });
    });
    expect(within(drawer).getByText(/3 concepts, 9 bindings written/i)).toBeInTheDocument();

    // 3. One-click Promote & Reject on inferred concept `urn:grafr:concept:checkout`
    await user.click(
      within(drawer).getByRole('button', { name: /promote urn:grafr:concept:checkout/i }),
    );
    await waitFor(() => {
      expect(curateCalls[0]).toEqual({
        action: 'promote',
        targets: ['urn:grafr:concept:checkout'],
      });
    });

    await user.click(
      within(drawer).getByRole('button', { name: /reject urn:grafr:concept:checkout/i }),
    );
    await waitFor(() => {
      expect(curateCalls[1]).toEqual({
        action: 'reject',
        targets: ['urn:grafr:concept:checkout'],
      });
    });

    // 4. Merge duplicate DomainConcepts
    await user.type(
      within(drawer).getByLabelText(/source concept iri/i),
      'urn:grafr:concept:checkout',
    );
    await user.type(
      within(drawer).getByLabelText(/target concept iri/i),
      'urn:grafr:concept:orders',
    );
    await user.click(within(drawer).getByRole('button', { name: /merge concepts/i }));
    await waitFor(() => {
      expect(curateCalls[2]).toEqual({
        action: 'merge',
        source_concept_iri: 'urn:grafr:concept:checkout',
        target_concept_iri: 'urn:grafr:concept:orders',
      });
    });
  });

  it('activates one-click SHACL templates and displays Governance, Semantic Gate, and Behavioral Gate verification results', async () => {
    const user = userEvent.setup();
    const installedTemplates: InstallShapeTemplateRequest[] = [];
    let currentShapes: ShapesListReport = defaultShapes();

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = init?.method ?? 'GET';

      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/shacl-repo', port: 7878, pid: 4 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url === '/api/v1/shapes' && method === 'GET') {
        return new Response(JSON.stringify(currentShapes), { status: 200 });
      }
      if (url === '/api/v1/shapes/template' && method === 'POST') {
        const body = JSON.parse(String(init?.body)) as InstallShapeTemplateRequest;
        installedTemplates.push(body);
        currentShapes = {
          ...currentShapes,
          files: [
            {
              relative_path: '.grafr/shapes/architecture.shacl.ttl',
              node_shapes: ['https://grafr.dev/ontology/core#NoCircularModulesShape'],
              triple_count: 18,
            },
          ],
        };
        return new Response(
          JSON.stringify({
            shape_iri: `https://grafr.dev/ontology/core#${body.template}`,
            file_path: '/tmp/shacl-repo/.grafr/shapes/architecture.shacl.ttl',
            total_triples: 18,
          }),
          { status: 200 },
        );
      }
      if (url === '/api/v1/verify/run' && method === 'POST') {
        const report: VerificationReport = {
          passed: false,
          worktree: '/tmp/shacl-repo',
          baseline: 'HEAD',
          include_heuristic: false,
          governance: {
            passed: true,
            baseline: 'HEAD',
            allow_governance_edits: true,
            authorized_realized_by_count: 0,
            violations: [],
          },
          semantic_gate: {
            passed: false,
            skipped: false,
            shapes_files: ['.grafr/shapes/architecture.shacl.ttl'],
            include_heuristic: false,
            filtered_heuristic_relations: 1,
            change_plan_operations: 0,
            unsatisfied_plan_operations: [],
            violations: [
              {
                focus_node: 'urn:grafr:entity:src/api/mod.rs',
                constraint_component: 'SPARQLConstraintComponent',
                severity: 'Violation',
                message: 'Circular module dependency detected',
              },
            ],
          },
          behavioral_gate: {
            passed: true,
            skipped: false,
            trusted: true,
            trust_status: 'trusted',
            configured_commands: 1,
            results: [
              {
                phase: 'test',
                command: 'cargo test',
                passed: true,
                exit_code: 0,
                stdout: 'test result: ok',
                stderr: '',
                duration_ms: 420,
              },
            ],
          },
        };
        return new Response(JSON.stringify(report), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:concept:orders');

    await user.click(screen.getByRole('button', { name: /shacl & verify/i }));
    const drawer = await screen.findByTestId('shacl-shapes-drawer');

    // One-click templates: no-circular-modules, require-endpoint-concept, forbid-dependency
    await user.click(
      within(drawer).getByRole('button', { name: /enable no-circular-modules/i }),
    );
    await waitFor(() => {
      expect(installedTemplates[0]).toEqual({ template: 'no-circular-modules' });
    });
    expect(await within(drawer).findByText(/architecture\.shacl\.ttl/i)).toBeInTheDocument();

    await user.click(
      within(drawer).getByRole('button', { name: /enable require-endpoint-concept/i }),
    );
    await waitFor(() => {
      expect(installedTemplates[1]).toEqual({ template: 'require-endpoint-concept' });
    });

    await user.type(within(drawer).getByLabelText(/forbid from prefix/i), 'src/api');
    await user.type(within(drawer).getByLabelText(/forbid target module or package/i), 'src/legacy');
    await user.click(within(drawer).getByRole('button', { name: /enable forbid-dependency/i }));
    await waitFor(() => {
      expect(installedTemplates[2]).toEqual({
        template: 'forbid-dependency',
        from: 'src/api',
        to: 'src/legacy',
      });
    });

    // Run Dual-Verification Gate
    await user.click(within(drawer).getByRole('button', { name: /run dual-verification gate/i }));
    expect(
      await within(drawer).findByText(/Circular module dependency detected/i),
    ).toBeInTheDocument();
    expect(within(drawer).getByText(/Governance: PASSED/i)).toBeInTheDocument();
    expect(within(drawer).getByText(/Semantic Gate: FAILED/i)).toBeInTheDocument();
    expect(within(drawer).getByText(/Behavioral Gate: PASSED/i)).toBeInTheDocument();
  });

  it('executes SPARQL workbench queries + confirmed updates and highlights matched_iris nodes on the React Flow canvas', async () => {
    const user = userEvent.setup();
    const sparqlCalls: Array<{ query: string; confirm_update: boolean }> = [];

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = init?.method ?? 'GET';

      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/sparql-repo', port: 7878, pid: 5 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      if (url === '/api/v1/sparql' && method === 'POST') {
        const body = JSON.parse(String(init?.body)) as {
          query: string;
          confirm_update: boolean;
        };
        sparqlCalls.push(body);
        if (body.confirm_update) {
          const updResp: SparqlResponse = {
            kind: 'update',
            applied: true,
            graphs: { vocabulary: 6, semantic: 12 },
            matched_iris: [],
          };
          return new Response(JSON.stringify(updResp), { status: 200 });
        }
        const selectResp: SparqlResponse = {
          kind: 'select',
          head: { vars: ['concept', 'label'] },
          results: {
            bindings: [
              {
                concept: { type: 'uri', value: 'urn:grafr:concept:orders' },
                label: { type: 'literal', value: 'Order Management' },
              },
            ],
          },
          matched_iris: ['urn:grafr:concept:orders'],
        };
        return new Response(JSON.stringify(selectResp), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);
    const ordersBefore = await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    const checkoutBefore = screen.getByTestId('c4-node-urn:grafr:concept:checkout');
    expect(ordersBefore).toHaveAttribute('data-sparql-highlighted', 'false');
    expect(checkoutBefore).toHaveAttribute('data-sparql-highlighted', 'false');

    await user.click(screen.getByRole('button', { name: /sparql workbench/i }));
    const drawer = await screen.findByTestId('sparql-workbench-drawer');

    await user.click(within(drawer).getByRole('button', { name: /execute sparql/i }));
    await waitFor(() => {
      expect(sparqlCalls[0]?.confirm_update).toBe(false);
    });

    // Matched IRI node is visually highlighted directly on the React Flow canvas!
    await waitFor(() => {
      expect(screen.getByTestId('c4-node-urn:grafr:concept:orders')).toHaveAttribute(
        'data-sparql-highlighted',
        'true',
      );
      expect(screen.getByTestId('c4-node-urn:grafr:concept:checkout')).toHaveAttribute(
        'data-sparql-highlighted',
        'false',
      );
    });
    expect(
      within(screen.getByTestId('c4-node-urn:grafr:concept:orders')).getByText('SPARQL Match'),
    ).toBeInTheDocument();

    // Explicit checkbox-confirmed SPARQL Update
    const confirmCheckbox = within(drawer).getByRole('checkbox', {
      name: /confirm sparql update/i,
    });
    expect(confirmCheckbox).not.toBeChecked();
    await user.click(confirmCheckbox);
    await user.click(within(drawer).getByRole('button', { name: /execute sparql/i }));

    await waitFor(() => {
      expect(sparqlCalls[1]?.confirm_update).toBe(true);
    });
    expect(await within(drawer).findByText(/SPARQL Update applied/i)).toBeInTheDocument();
  });

  it('transitions node health badges and verification banner in real time across all 8 WS /api/v1/events event types', async () => {
    let currentBadges: HealthBadge[] = ['inferred'];
    let hierarchyFetchCount = 0;

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();

      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/ws-repo', port: 7878, pid: 6 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        hierarchyFetchCount += 1;
        const base = sampleLevel1Hierarchy();
        base.nodes = [
          {
            ...base.nodes[0],
            badges: [...currentBadges],
          },
        ];
        base.edges = [];
        return new Response(JSON.stringify(base), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);
    const initialNode = await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    expect(initialNode.querySelector('[data-badge="inferred"]')).toBeInTheDocument();
    expect(initialNode.querySelector('[data-badge="drifted"]')).toBeNull();

    const ws = FakeWebSocket.instances[0];
    expect(ws).toBeDefined();

    // 1. drift_detected -> adds amber `drifted` badge
    currentBadges = ['inferred', 'drifted'];
    act(() => {
      ws.emitServerEvent('drift_detected', 1, { newly_drifted_bindings: ['urn:grafr:binding:b1'] });
    });
    await waitFor(() => {
      const node = screen.getByTestId('c4-node-urn:grafr:concept:orders');
      expect(node.querySelector('[data-badge="drifted"]')).toBeInTheDocument();
    });

    // 2. Exercise index_updated, bindings_relocated, semantic_updated, shapes_updated, graph_updated, plan_updated
    let seq = 2;
    for (const evName of [
      'index_updated',
      'bindings_relocated',
      'semantic_updated',
      'shapes_updated',
      'graph_updated',
      'plan_updated',
    ]) {
      const prevCount = hierarchyFetchCount;
      if (evName === 'semantic_updated') {
        currentBadges = ['curated', 'drifted'];
      }
      if (evName === 'plan_updated') {
        currentBadges = ['curated', 'pending_change', 'gate_failed'];
      }
      act(() => {
        ws.emitServerEvent(evName, seq++, {});
      });
      await waitFor(() => {
        expect(hierarchyFetchCount).toBeGreaterThan(prevCount);
      });
    }

    await waitFor(() => {
      const node = screen.getByTestId('c4-node-urn:grafr:concept:orders');
      expect(node.querySelector('[data-badge="curated"]')).toBeInTheDocument();
      expect(node.querySelector('[data-badge="pending_change"]')).toBeInTheDocument();
      expect(node.querySelector('[data-badge="gate_failed"]')).toBeInTheDocument();
    });

    // 3. verification_completed (failing -> then green reconciliation!) updates live verification banner & clears gate_failed
    act(() => {
      ws.emitServerEvent('verification_completed', seq++, {
        passed: false,
        governance_passed: true,
        semantic_passed: false,
        behavioral_passed: true,
        shacl_violation_count: 1,
        unsatisfied_plan_count: 1,
      });
    });
    const failBanner = await screen.findByTestId('live-verification-banner');
    expect(failBanner).toHaveTextContent(/Verification FAILED/i);

    currentBadges = ['curated'];
    act(() => {
      ws.emitServerEvent('verification_completed', seq++, {
        passed: true,
        governance_passed: true,
        semantic_passed: true,
        behavioral_passed: true,
        shacl_violation_count: 0,
        unsatisfied_plan_count: 0,
      });
    });
    await waitFor(() => {
      expect(screen.getByTestId('live-verification-banner')).toHaveTextContent(
        /Verification PASSED/i,
      );
      const node = screen.getByTestId('c4-node-urn:grafr:concept:orders');
      expect(node.querySelector('[data-badge="curated"]')).toBeInTheDocument();
      expect(node.querySelector('[data-badge="gate_failed"]')).toBeNull();
    });
  });

  it('supports manual token login after 401 and marking an inspected canvas edge as ForbidRelation', async () => {
    const user = userEvent.setup();
    let authed = false;
    const planMutations: PlanMutateRequest[] = [];

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = init?.method ?? 'GET';

      if (url === '/api/v1/auth/session' && method === 'GET') {
        return authed
          ? new Response(JSON.stringify({ authenticated: true, worktree: '/tmp/manual-auth' }), {
              status: 200,
            })
          : new Response(JSON.stringify({ error: 'unauthorized' }), { status: 401 });
      }
      if (url === '/api/v1/auth/session' && method === 'POST') {
        authed = true;
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/manual-auth', port: 7878 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan') && method === 'GET') {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url === '/api/v1/plan/mutate' && method === 'POST') {
        const body = JSON.parse(String(init?.body)) as PlanMutateRequest;
        planMutations.push(body);
        return new Response(
          JSON.stringify({ outcome: { result: 'ok' }, plan: emptyPlan() }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    const { container } = render(<StudioApp />);
    await screen.findByTestId('studio-unauthenticated');

    await user.type(screen.getByLabelText(/daemon token/i), 'manual-token-xyz');
    await user.click(screen.getByRole('button', { name: /authenticate/i }));

    await screen.findByText('/tmp/manual-auth');
    await screen.findByTestId('c4-node-urn:grafr:concept:orders');

    // Click rendered SVG edge to open Relation Inspector and click Mark as ForbidRelation
    await waitFor(() => {
      expect(container.querySelector('.react-flow__edge')).not.toBeNull();
    });
    const edgeEl = container.querySelector('.react-flow__edge') as HTMLElement;
    await user.click(edgeEl);

    const inspector = await screen.findByTestId('neighborhood-inspector');
    await user.click(within(inspector).getByRole('button', { name: /mark as forbidrelation/i }));

    await waitFor(() => {
      expect(planMutations[0]).toEqual({
        action: 'forbid_relation',
        source: 'urn:grafr:concept:checkout',
        target: 'urn:grafr:concept:orders',
        relation_kind: 'dependsOn',
      });
    });
  });

  it('produces identical deterministic ELK layered coordinates across runs and strictly enforces <150 visible items client-side', async () => {
    const nodes = Array.from({ length: 110 }, (_, idx) => ({
      id: `urn:grafr:entity:src/mod_${idx}.rs`,
      kind: 'module',
      entity_kind: 'Module',
      label: `src/mod_${idx}.rs`,
      drilldown_parent: `urn:grafr:entity:src/mod_${idx}.rs`,
      in_parent_scope: true,
      member_module_count: 1,
      member_entity_count: 2,
      badges: (idx === 0 ? ['gate_failed'] : []) as HealthBadge[],
    }));
    const edges = Array.from({ length: 109 }, (_, idx) => ({
      id: `edge:depends_on:${idx}->${idx + 1}`,
      source: `urn:grafr:entity:src/mod_${idx}.rs`,
      target: `urn:grafr:entity:src/mod_${idx + 1}.rs`,
      kind: 'depends_on',
      confidence: 'resolved',
      weight: 1,
    }));

    const first = await computeDeterministicC4Layout({
      level: 2,
      nodes,
      edges,
      serverTruncated: false,
      serverHiddenNodes: 0,
      serverHiddenEdges: 0,
      plan: null,
      highlightedIris: new Set(),
      selectedNodeId: null,
      onDrillDown: () => {},
      onInspect: () => {},
    });

    const second = await computeDeterministicC4Layout({
      level: 2,
      nodes: [...nodes].reverse(),
      edges: [...edges].reverse(),
      serverTruncated: false,
      serverHiddenNodes: 0,
      serverHiddenEdges: 0,
      plan: null,
      highlightedIris: new Set(),
      selectedNodeId: null,
      onDrillDown: () => {},
      onInspect: () => {},
    });

    expect(first.truncated).toBe(true);
    expect(first.nodes.length + first.edges.length).toBeLessThan(150);
    expect(first.nodes.map((n) => ({ id: n.id, position: n.position }))).toEqual(
      second.nodes.map((n) => ({ id: n.id, position: n.position })),
    );
  });

  it('renders planned_require edges in blue dashed with REQUIRED label, planned_forbid in red dashed FORBIDDEN, and drills planned_module nodes', async () => {
    const user = userEvent.setup();
    const requestedUrls: string[] = [];

    const l2Planned: HierarchyResponse = {
      level: 2,
      lens: 'domain',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 4,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:entity:src/api/mod.rs',
          kind: 'module',
          entity_kind: 'Module',
          label: 'src/api/mod.rs',
          drilldown_parent: 'urn:grafr:entity:src/api/mod.rs',
          in_parent_scope: true,
          repo_path: 'src/api/mod.rs',
          language: 'rust',
          member_module_count: 1,
          member_entity_count: 1,
          badges: ['curated', 'pending_change'],
        },
        {
          id: 'urn:grafr:entity:src/payments/gateway.rs',
          kind: 'planned_module',
          entity_kind: 'Module',
          label: 'src/payments/gateway.rs',
          drilldown_parent: 'urn:grafr:entity:src/payments/gateway.rs',
          in_parent_scope: true,
          repo_path: 'src/payments/gateway.rs',
          member_module_count: 1,
          member_entity_count: 1,
          badges: ['pending_change', 'gate_failed'],
        },
      ],
      edges: [
        {
          id: 'edge:planned_require:src/api->src/payments/gateway.rs',
          source: 'urn:grafr:entity:src/api/mod.rs',
          target: 'urn:grafr:entity:src/payments/gateway.rs',
          kind: 'planned_require',
          confidence: 'planned',
          weight: 1,
        },
        {
          id: 'edge:planned_forbid:src/payments/gateway.rs->src/api/mod.rs',
          source: 'urn:grafr:entity:src/payments/gateway.rs',
          target: 'urn:grafr:entity:src/api/mod.rs',
          kind: 'planned_forbid',
          confidence: 'planned',
          weight: 1,
        },
      ],
    };

    const l3Planned: HierarchyResponse = {
      level: 3,
      lens: 'domain',
      parent: 'urn:grafr:entity:src/payments/gateway.rs',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 1,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:plan:require-entity:charge',
          kind: 'planned_entity',
          entity_kind: 'Callable',
          label: 'charge',
          in_parent_scope: true,
          repo_path: 'src/payments/gateway.rs',
          member_module_count: 0,
          member_entity_count: 0,
          badges: ['pending_change', 'gate_failed'],
        },
      ],
      edges: [],
    };

    const layoutCheck = await computeDeterministicC4Layout({
      level: 2,
      nodes: l2Planned.nodes,
      edges: l2Planned.edges,
      serverTruncated: false,
      serverHiddenNodes: 0,
      serverHiddenEdges: 0,
      plan: null,
      highlightedIris: new Set(),
      selectedNodeId: null,
      onDrillDown: () => {},
      onInspect: () => {},
    });

    const reqEdge = layoutCheck.edges.find((e) => e.data?.edge.kind === 'planned_require');
    expect(reqEdge).toBeDefined();
    expect(reqEdge?.style?.stroke).toBe('#3b82f6');
    expect(reqEdge?.style?.strokeDasharray).toBe('6 4');
    expect(String(reqEdge?.label)).toContain('REQUIRED');

    const forbidEdge = layoutCheck.edges.find((e) => e.data?.edge.kind === 'planned_forbid');
    expect(forbidEdge).toBeDefined();
    expect(forbidEdge?.style?.stroke).toBe('#ef4444');
    expect(forbidEdge?.style?.strokeDasharray).toBe('6 4');
    expect(String(forbidEdge?.label)).toContain('FORBIDDEN');

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      requestedUrls.push(url);
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/planned-repo', port: 7878, pid: 7 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        const parsed = new URL(url, 'http://127.0.0.1:7878');
        const reqLevel = parsed.searchParams.get('level');
        if (reqLevel === '2') {
          return new Response(JSON.stringify(l2Planned), { status: 200 });
        }
        if (reqLevel === '3') {
          return new Response(JSON.stringify(l3Planned), { status: 200 });
        }
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    const { container } = render(<StudioApp />);
    const ordersCluster = await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    await user.click(within(ordersCluster).getByRole('button', { name: /drill down/i }));

    const plannedModNode = await screen.findByTestId(
      'c4-node-urn:grafr:entity:src/payments/gateway.rs',
    );
    await waitFor(() => {
      const edgePaths = Array.from(container.querySelectorAll('.react-flow__edge-path'));
      expect(edgePaths.length).toBe(2);
      const hasBlueDashed = edgePaths.some((el) => {
        const style = el.getAttribute('style') ?? '';
        return (
          (style.includes('#3b82f6') || style.includes('rgb(59, 130, 246)')) &&
          style.includes('stroke-dasharray: 6 4')
        );
      });
      expect(hasBlueDashed).toBe(true);
    });

    // Planned module is clickable/drillable into Level 3 without calling neighborhood 404 on inspect
    await user.click(within(plannedModNode).getByRole('button', { name: /inspect/i }));
    expect(requestedUrls.some((u) => u.includes('/api/v1/graph/neighborhood'))).toBe(false);

    await user.click(within(plannedModNode).getByRole('button', { name: /drill down/i }));
    expect(
      await screen.findByTestId('c4-node-urn:grafr:plan:require-entity:charge'),
    ).toBeInTheDocument();
  });

  it('reconnects WebSocket with capped exponential backoff (500ms -> 1s -> 2s -> 5s), handles resync_required, and updates nav.l2Parent on bindings_relocated', async () => {
    class ManualWebSocket {
      static instances: ManualWebSocket[] = [];
      static readonly CONNECTING = 0;
      static readonly OPEN = 1;
      static readonly CLOSING = 2;
      static readonly CLOSED = 3;

      readonly url: string;
      readyState = ManualWebSocket.CONNECTING;
      onopen: ((ev: Event) => void) | null = null;
      onmessage: ((ev: MessageEvent) => void) | null = null;
      onclose: ((ev: CloseEvent) => void) | null = null;
      onerror: ((ev: Event) => void) | null = null;

      constructor(url: string | URL) {
        this.url = String(url);
        ManualWebSocket.instances.push(this);
      }

      triggerOpen() {
        this.readyState = ManualWebSocket.OPEN;
        this.onopen?.(new Event('open'));
      }

      emitServerEvent(event: string, sequence: number, payload: Record<string, unknown> = {}) {
        this.onmessage?.(
          new MessageEvent('message', {
            data: JSON.stringify({ event, sequence, payload }),
          }),
        );
      }

      send(_data: string) {}

      close() {
        this.readyState = ManualWebSocket.CLOSED;
        this.onclose?.(new CloseEvent('close'));
      }
    }

    ManualWebSocket.instances = [];
    globalThis.WebSocket = ManualWebSocket as unknown as typeof WebSocket;

    const requestedUrls: string[] = [];
    const l2Hierarchy: HierarchyResponse = {
      level: 2,
      lens: 'domain',
      parent: 'urn:grafr:entity:src/billing/mod.rs',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 1,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:entity:src/billing/mod.rs',
          kind: 'module',
          entity_kind: 'Module',
          label: 'src/billing/mod.rs',
          drilldown_parent: 'urn:grafr:entity:src/billing/mod.rs',
          in_parent_scope: true,
          repo_path: 'src/billing/mod.rs',
          member_module_count: 1,
          member_entity_count: 1,
          badges: ['curated'],
        },
      ],
      edges: [],
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      requestedUrls.push(url);
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/ws-backoff', port: 7878, pid: 8 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        const parsed = new URL(url, 'http://127.0.0.1:7878');
        if (parsed.searchParams.get('level') === '2') {
          return new Response(JSON.stringify(l2Hierarchy), { status: 200 });
        }
        if (parsed.searchParams.get('level') === '3') {
          return new Response(
            JSON.stringify({
              ...l2Hierarchy,
              level: 3,
              parent: parsed.searchParams.get('parent') ?? undefined,
              nodes: [],
              edges: [],
            }),
            { status: 200 },
          );
        }
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    const { unmount } = render(<StudioApp />);
    const ordersNode = await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    expect(ManualWebSocket.instances).toHaveLength(1);
    act(() => {
      ManualWebSocket.instances[0]!.triggerOpen();
    });

    // Drill L1 -> L2 -> L3 (`src/billing/mod.rs`) before testing bindings_relocated
    const user = userEvent.setup();
    await user.click(within(ordersNode).getByRole('button', { name: /drill down/i }));
    const modNode = await screen.findByTestId('c4-node-urn:grafr:entity:src/billing/mod.rs');
    await user.click(within(modNode).getByRole('button', { name: /drill down/i }));
    await waitFor(() => {
      expect(
        requestedUrls.some(
          (u) =>
            u.includes('level=3') &&
            u.includes('parent=urn%3Agrafr%3Aentity%3Asrc%2Fbilling%2Fmod.rs'),
        ),
      ).toBe(true);
    });

    // Emit bindings_relocated for an entity inside src/billing/mod.rs -> updates nav.l2Parent!
    act(() => {
      ManualWebSocket.instances[0]!.emitServerEvent('bindings_relocated', 1, {
        relocated_entities: {
          'urn:grafr:entity:src/billing/mod.rs#charge_invoice':
            'urn:grafr:entity:src/payments/gateway.rs#charge_invoice',
        },
      });
    });
    await waitFor(() => {
      expect(
        requestedUrls.some(
          (u) =>
            u.includes('level=3') &&
            u.includes('parent=urn%3Agrafr%3Aentity%3Asrc%2Fpayments%2Fgateway.rs'),
        ),
      ).toBe(true);
    });

    // Emit resync_required -> triggers hierarchy refresh
    const countBeforeResync = requestedUrls.filter((u) => u.includes('/api/v1/graph/hierarchy')).length;
    act(() => {
      ManualWebSocket.instances[0]!.emitServerEvent('resync_required', 0, { skipped: 12 });
    });
    await waitFor(() => {
      expect(requestedUrls.filter((u) => u.includes('/api/v1/graph/hierarchy')).length).toBeGreaterThan(
        countBeforeResync,
      );
    });

    // Test capped exponential backoff: 500ms -> 1s -> 2s -> 5s -> 5s, reset on onopen, cleared on unmount
    vi.useFakeTimers();
    try {
      // 1st drop -> 500ms
      act(() => {
        ManualWebSocket.instances[0]!.close();
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(499);
      });
      expect(ManualWebSocket.instances).toHaveLength(1);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1);
      });
      expect(ManualWebSocket.instances).toHaveLength(2);

      // 2nd drop (before onopen) -> 1000ms
      act(() => {
        ManualWebSocket.instances[1]!.close();
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(999);
      });
      expect(ManualWebSocket.instances).toHaveLength(2);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1);
      });
      expect(ManualWebSocket.instances).toHaveLength(3);

      // 3rd drop -> 2000ms
      act(() => {
        ManualWebSocket.instances[2]!.close();
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1999);
      });
      expect(ManualWebSocket.instances).toHaveLength(3);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1);
      });
      expect(ManualWebSocket.instances).toHaveLength(4);

      // 4th drop -> 5000ms
      act(() => {
        ManualWebSocket.instances[3]!.close();
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(4999);
      });
      expect(ManualWebSocket.instances).toHaveLength(4);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1);
      });
      expect(ManualWebSocket.instances).toHaveLength(5);

      // 5th drop -> capped at 5000ms
      act(() => {
        ManualWebSocket.instances[4]!.close();
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(4999);
      });
      expect(ManualWebSocket.instances).toHaveLength(5);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1);
      });
      expect(ManualWebSocket.instances).toHaveLength(6);

      // Successful open resets backoff back to 500ms
      act(() => {
        ManualWebSocket.instances[5]!.triggerOpen();
        ManualWebSocket.instances[5]!.close();
      });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(500);
      });
      expect(ManualWebSocket.instances).toHaveLength(7);

      // Unmount clears pending reconnect timer
      act(() => {
        ManualWebSocket.instances[6]!.close();
      });
      unmount();
      await act(async () => {
        await vi.advanceTimersByTimeAsync(10_000);
      });
      expect(ManualWebSocket.instances).toHaveLength(7);
    } finally {
      vi.useRealTimers();
    }
  });

  it('shows error banner on failed mutations, supports Sign Out, renders 4 NeighborhoodInspector sections, excludes urn:grafr:cluster:*, and highlights Level 2 modules via SPARQL', async () => {
    const user = userEvent.setup();
    let deleteSessionCalled = false;

    const l1WithCluster: HierarchyResponse = {
      ...sampleLevel1Hierarchy(),
      nodes: [
        ...sampleLevel1Hierarchy().nodes,
        {
          id: 'urn:grafr:cluster:unmapped:src',
          kind: 'unmapped_cluster',
          label: 'Unmapped (src)',
          drilldown_parent: 'urn:grafr:cluster:unmapped:src',
          in_parent_scope: true,
          member_module_count: 1,
          member_entity_count: 1,
          badges: ['inferred'],
        },
      ],
    };

    const l2WithModule: HierarchyResponse = {
      level: 2,
      lens: 'domain',
      parent: 'urn:grafr:concept:orders',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 1,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:entity:src/orders.rs',
          kind: 'module',
          entity_kind: 'Module',
          label: 'src/orders.rs',
          drilldown_parent: 'urn:grafr:entity:src/orders.rs',
          in_parent_scope: true,
          repo_path: 'src/orders.rs',
          language: 'rust',
          member_module_count: 1,
          member_entity_count: 2,
          badges: ['inferred'],
        },
      ],
      edges: [],
    };

    const richNeighborhood: NeighborhoodResponse = {
      iri: 'urn:grafr:entity:src/orders.rs',
      resolved_target_kind: 'module',
      hops: 1,
      include_heuristic: false,
      seed_entities: ['urn:grafr:entity:src/orders.rs#submit_order'],
      entities: [
        {
          entity_iri: 'urn:grafr:entity:src/orders.rs#submit_order',
          entity_kind: 'Endpoint',
          repo_path: 'src/orders.rs',
          qualified_name: 'submit_order',
          language: 'rust',
          visibility: 'pub',
          signature: 'pub fn submit_order()',
          interface_fingerprint: 'blake3:sub1',
          architectural_roles: ['HttpHandler'],
          contract_keys: [],
          semantic_bindings: [],
          badges: ['inferred'],
        },
      ],
      external_symbols: [
        {
          symbol_iri: 'urn:grafr:ext:cargo:sqlx#query',
          ecosystem: 'cargo',
          package_name: 'sqlx',
          qualified_name: 'query',
        },
      ],
      relations: [
        {
          source_iri: 'urn:grafr:entity:src/orders.rs#submit_order',
          target_iri: 'urn:grafr:ext:cargo:sqlx#query',
          relation_kind: 'dependsOn',
          resolution_confidence: 'resolved',
        },
      ],
      contract_links: [],
      inbound_callers: [
        {
          entity_iri: 'urn:grafr:entity:web/checkout.ts#sendOrder',
          entity_kind: 'Callable',
          repo_path: 'web/checkout.ts',
          qualified_name: 'sendOrder',
          signature: 'export function sendOrder()',
          relation_kind: 'communicatesVia',
          target_iri: 'urn:grafr:entity:src/orders.rs#submit_order',
        },
      ],
      domain_concepts: [
        {
          concept_iri: 'urn:grafr:concept:orders',
          pref_label: 'Order Management',
          alt_labels: ['Orders'],
          definition: 'Order lifecycle domain',
          broader_iris: [],
          curation_state: 'inferred',
          bound_entity_count: 1,
          bound_entities: ['urn:grafr:entity:src/orders.rs#submit_order'],
        },
      ],
      active_change_operations: [],
      shacl_violations: [],
      badges_by_iri: {},
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = init?.method ?? 'GET';

      if (url === '/api/v1/auth/session' && method === 'GET') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/ux-repo', port: 7878, pid: 9 }),
          { status: 200 },
        );
      }
      if (url === '/api/v1/auth/session' && method === 'DELETE') {
        deleteSessionCalled = true;
        return new Response(JSON.stringify({ authenticated: false }), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        const parsed = new URL(url, 'http://127.0.0.1:7878');
        if (parsed.searchParams.get('level') === '2') {
          return new Response(JSON.stringify(l2WithModule), { status: 200 });
        }
        return new Response(JSON.stringify(l1WithCluster), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/neighborhood')) {
        return new Response(JSON.stringify(richNeighborhood), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan') && method === 'GET') {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url === '/api/v1/plan/mutate' && method === 'POST') {
        return new Response(JSON.stringify({ error: 'Invalid relation endpoints' }), {
          status: 400,
        });
      }
      if (url === '/api/v1/semantic/curate' && method === 'POST') {
        return new Response(JSON.stringify({ error: 'Curated protection error' }), {
          status: 409,
        });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      if (url === '/api/v1/sparql' && method === 'POST') {
        return new Response(
          JSON.stringify({
            kind: 'select',
            head: { vars: ['ent'] },
            results: {
              bindings: [
                {
                  ent: {
                    type: 'uri',
                    value: 'urn:grafr:entity:src/orders.rs#submit_order',
                  },
                },
              ],
            },
            matched_iris: ['urn:grafr:entity:src/orders.rs#submit_order'],
          }),
          { status: 200 },
        );
      }
      return new Response('{}', { status: 404 });
    });

    const { container } = render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:concept:orders');

    // 1. Cluster urn:grafr:cluster:* must NOT show Promote/Reject buttons in SemanticCurationDrawer or NeighborhoodInspector
    await user.click(screen.getByRole('button', { name: /semantic & curation/i }));
    const semDrawer = await screen.findByTestId('semantic-curation-drawer');
    expect(
      within(semDrawer).queryByRole('button', { name: /promote urn:grafr:cluster:unmapped:src/i }),
    ).toBeNull();
    expect(
      within(semDrawer).getByRole('button', { name: /promote urn:grafr:concept:checkout/i }),
    ).toBeInTheDocument();
    await user.click(within(semDrawer).getByRole('button', { name: /close/i }));

    const clusterNode = screen.getByTestId('c4-node-urn:grafr:cluster:unmapped:src');
    await user.click(within(clusterNode).getByRole('button', { name: /inspect/i }));
    const clusterInspector = await screen.findByTestId('neighborhood-inspector');
    expect(within(clusterInspector).queryByRole('button', { name: /promote to curated/i })).toBeNull();
    expect(within(clusterInspector).queryByRole('button', { name: /reject inferred/i })).toBeNull();

    // 2. Failed edge mutation surfaces visible error banner instead of silent unhandled rejection
    await waitFor(() => {
      expect(container.querySelector('.react-flow__edge')).not.toBeNull();
    });
    await user.click(container.querySelector('.react-flow__edge') as HTMLElement);
    const edgeInspector = await screen.findByTestId('neighborhood-inspector');
    await user.click(within(edgeInspector).getByRole('button', { name: /mark as forbidrelation/i }));
    expect(await screen.findByTestId('studio-error-banner')).toHaveTextContent(
      /Invalid relation endpoints/i,
    );

    // 3. Drill to Level 2 module: Inspect renders all 4 new NeighborhoodInspector sections + failed curate error banner
    const ordersNode = screen.getByTestId('c4-node-urn:grafr:concept:orders');
    await user.click(within(ordersNode).getByRole('button', { name: /drill down/i }));
    const moduleNode = await screen.findByTestId('c4-node-urn:grafr:entity:src/orders.rs');

    await user.click(within(moduleNode).getByRole('button', { name: /inspect/i }));
    const modInspector = await screen.findByTestId('neighborhood-inspector');
    expect(await within(modInspector).findByTestId('inspector-inbound-callers')).toHaveTextContent(
      /sendOrder/,
    );
    expect(within(modInspector).getByTestId('inspector-external-symbols')).toHaveTextContent(
      /cargo:sqlx#query/,
    );
    expect(within(modInspector).getByTestId('inspector-relations')).toHaveTextContent(
      /dependsOn, resolved/,
    );
    expect(within(modInspector).getByTestId('inspector-domain-concepts')).toHaveTextContent(
      /Order Management/,
    );

    await user.click(within(modInspector).getByRole('button', { name: /reject inferred/i }));
    expect(await screen.findByTestId('studio-error-banner')).toHaveTextContent(
      /Curated protection error/i,
    );

    // 4. SPARQL Workbench query returning entity IRI highlights enclosing Level 2 Module node!
    await user.click(screen.getByRole('button', { name: /sparql workbench/i }));
    const sparqlDrawer = await screen.findByTestId('sparql-workbench-drawer');
    await user.click(within(sparqlDrawer).getByRole('button', { name: /execute sparql/i }));
    await waitFor(() => {
      expect(screen.getByTestId('c4-node-urn:grafr:entity:src/orders.rs')).toHaveAttribute(
        'data-sparql-highlighted',
        'true',
      );
    });

    // 5. Sign Out button calls DELETE /api/v1/auth/session and returns to unauthenticated state
    await user.click(screen.getByRole('button', { name: /sign out/i }));
    await screen.findByTestId('studio-unauthenticated');
    expect(deleteSessionCalled).toBe(true);
  });

  it('disables live enrichment for CLI-agent providers, allows dry-run, and displays HTTP 403 errors', async () => {
    const user = userEvent.setup();
    let returnConfigCliOnly = false;
    let returnForbiddenOnLive = false;

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = init?.method ?? 'GET';

      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/cli-repo', port: 7878, pid: 4 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      if (url === '/api/v1/semantic/enrich' && method === 'POST') {
        const body = JSON.parse(String(init?.body)) as SemanticEnrichRequest;
        if (!body.dry_run && returnForbiddenOnLive) {
          return new Response(
            JSON.stringify({ error: "CLI-agent enrichment provider 'agy' is CLI-only" }),
            { status: 403 },
          );
        }
        const report: EnrichReport = {
          dry_run: body.dry_run,
          provider: body.provider ?? (returnConfigCliOnly ? 'agy' : 'ollama'),
          model: 'default',
          endpoint: 'cli:agy',
          cli_only: body.provider === 'agy' || returnConfigCliOnly,
          credential_configured: true,
          entities_count: 5,
          existing_concepts_count: 1,
          proposed_concepts_written: 0,
          proposed_bindings_written: 0,
          skipped_curated_concepts: 0,
          skipped_curated_bindings: 0,
          usage: { input_tokens: 400, output_tokens: 150, total_tokens: 550 },
          estimated_cost_usd: 0,
        };
        return new Response(JSON.stringify(report), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:concept:checkout');
    await user.click(screen.getByRole('button', { name: /semantic & curation/i }));
    const drawer = await screen.findByTestId('semantic-curation-drawer');

    // 1. HTTP 403 error on live enrichment renders clearly in alert banner
    returnForbiddenOnLive = true;
    await user.click(within(drawer).getByRole('button', { name: /run live enrichment/i }));
    expect(await within(drawer).findByRole('alert')).toHaveTextContent(/cli-only/i);

    // 2. Typing `agy` allows dry-run estimate, disables live button, and shows CLI hint
    const providerInput = within(drawer).getByLabelText(/provider override/i);
    await user.type(providerInput, 'agy');
    expect(within(drawer).getByRole('button', { name: /estimate tokens & cost/i })).toBeEnabled();
    expect(within(drawer).getByRole('button', { name: /run live enrichment/i })).toBeDisabled();
    expect(within(drawer).getByTestId('cli-only-enrichment-notice')).toHaveTextContent(
      /grafr enrich --provider agy/i,
    );
    await user.click(within(drawer).getByRole('button', { name: /estimate tokens & cost/i }));
    expect(await within(drawer).findByText(/550/)).toBeInTheDocument();

    // 3. Typing `custom-cli` disables both buttons
    await user.clear(providerInput);
    await user.type(providerInput, 'custom-cli');
    expect(within(drawer).getByRole('button', { name: /estimate tokens & cost/i })).toBeDisabled();
    expect(within(drawer).getByRole('button', { name: /run live enrichment/i })).toBeDisabled();
    expect(within(drawer).getByTestId('cli-only-enrichment-notice')).toHaveTextContent(
      /grafr enrich --command/i,
    );

    // 4. Clearing override when dry-run reported config `cli_only: true` keeps live button disabled
    await user.clear(providerInput);
    returnConfigCliOnly = true;
    await user.click(within(drawer).getByRole('button', { name: /estimate tokens & cost/i }));
    await waitFor(() => {
      expect(within(drawer).getByRole('button', { name: /run live enrichment/i })).toBeDisabled();
    });
    expect(within(drawer).getByTestId('cli-only-enrichment-notice')).toHaveTextContent(
      /grafr enrich --provider agy/i,
    );
  });
});

describe('Explorer (PM) Mode & Dual-Audience Studio', () => {
  const originalWebSocket = globalThis.WebSocket;

  beforeEach(() => {
    FakeWebSocket.instances = [];
    globalThis.WebSocket = FakeWebSocket as unknown as typeof WebSocket;
    window.localStorage.clear();
    window.history.replaceState(null, '', '/');
  });

  afterEach(() => {
    vi.restoreAllMocks();
    window.localStorage.clear();
    globalThis.WebSocket = originalWebSocket;
  });

  function explorerLevel1Root(): HierarchyResponse {
    return {
      level: 1,
      lens: 'domain',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 1,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:concept:commerce',
          kind: 'domain_concept',
          label: 'Commerce',
          display_name: 'Commerce',
          summary: 'Handles storefront checkout, customer payments, and billing lifecycles.',
          summary_source: 'curated',
          has_child_concepts: true,
          drilldown_parent: 'urn:grafr:concept:commerce',
          in_parent_scope: true,
          curation_state: 'curated',
          member_module_count: 3,
          member_entity_count: 10,
          badges: ['curated'],
        },
      ],
      edges: [],
    };
  }

  function explorerSubConcepts(): HierarchyResponse {
    return {
      level: 1,
      lens: 'domain',
      parent: 'urn:grafr:concept:commerce',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 1,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:concept:billing',
          kind: 'domain_concept',
          label: 'Billing',
          display_name: 'Billing',
          summary: 'Charges customer cards, issues receipts, and tracks refunds.',
          summary_source: 'inferred',
          has_child_concepts: false,
          broader_concepts: ['urn:grafr:concept:commerce'],
          drilldown_parent: 'urn:grafr:concept:billing',
          in_parent_scope: true,
          curation_state: 'inferred',
          member_module_count: 1,
          member_entity_count: 2,
          badges: ['inferred'],
        },
      ],
      edges: [],
    };
  }

  function explorerBillingModules(): HierarchyResponse {
    return {
      level: 2,
      lens: 'domain',
      parent: 'urn:grafr:concept:billing',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 1,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:entity:src/checkout.rs',
          kind: 'module',
          entity_kind: 'Module',
          label: 'src/checkout.rs',
          display_name: 'checkout.rs',
          summary: 'Coordinates card validation and payment gateway charges.',
          summary_source: 'docstring',
          repo_path: 'src/checkout.rs',
          drilldown_parent: 'urn:grafr:entity:src/checkout.rs',
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 2,
          badges: ['curated'],
        },
      ],
      edges: [],
    };
  }

  function explorerCheckoutEntities(): HierarchyResponse {
    return {
      level: 3,
      lens: 'domain',
      parent: 'urn:grafr:entity:src/checkout.rs',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 1,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:entity:src/checkout.rs#charge_card',
          kind: 'callable',
          entity_kind: 'Callable',
          label: 'charge_card',
          display_name: 'charge_card',
          summary: 'Charges the customer payment card and records the transaction.',
          summary_source: 'docstring',
          repo_path: 'src/checkout.rs',
          signature: 'pub fn charge_card(amount: u64) -> Result<Receipt>',
          start_line: 10,
          end_line: 18,
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 0,
          domain_concepts: ['Billing'],
          badges: ['curated'],
        },
      ],
      edges: [],
    };
  }

  function emptyNeighborhood(iri: string): NeighborhoodResponse {
    return {
      iri,
      resolved_target_kind: 'callable',
      hops: 1,
      include_heuristic: false,
      seed_entities: [iri],
      entities: [],
      external_symbols: [],
      relations: [],
      contract_links: [],
      inbound_callers: [],
      domain_concepts: [],
      active_change_operations: [],
      shacl_violations: [],
      badges_by_iri: {},
    };
  }

  it('defaults "/" to Explorer Mode with plain-English summaries, no raw IRIs on cards, and hides engineering drawers', async () => {
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/pm-repo' }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(explorerLevel1Root()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);

    expect(await screen.findByTestId('mode-toggle-explorer')).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByTestId('mode-toggle-architect')).toHaveAttribute('aria-pressed', 'false');

    const card = await screen.findByTestId('c4-node-urn:grafr:concept:commerce');
    expect(within(card).getByText('Business Capability')).toBeInTheDocument();
    expect(
      within(card).getByText(/handles storefront checkout, customer payments/i),
    ).toBeInTheDocument();
    expect(within(card).getByText('Verified')).toBeInTheDocument();
    expect(within(card).getByRole('button', { name: 'Details' })).toBeInTheDocument();
    expect(within(card).getByRole('button', { name: 'Explore Inside' })).toBeInTheDocument();
    expect(card.textContent).not.toContain('urn:grafr:');

    expect(screen.queryByRole('button', { name: /sparql workbench/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /shacl & verify/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /^change plan/i })).not.toBeInTheDocument();
    expect(screen.getByTestId('global-search-input')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /change requests/i })).toBeInTheDocument();
  });

  it('switches to Architect Mode, reveals engineering drawers & Drill Down, and persists in localStorage', async () => {
    const user = userEvent.setup();

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/pm-repo' }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(explorerLevel1Root()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    const { unmount } = render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:concept:commerce');

    await user.click(screen.getByTestId('mode-toggle-architect'));

    expect(window.localStorage.getItem('grafr_studio_mode')).toBe('architect');
    expect(screen.getByRole('button', { name: /sparql workbench/i })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /shacl & verify/i })).toBeInTheDocument();

    const card = await screen.findByTestId('c4-node-urn:grafr:concept:commerce');
    expect(await within(card).findByRole('button', { name: 'Drill Down' })).toBeInTheDocument();

    // Reloading without ?mode= should read persisted localStorage mode.
    unmount();
    render(<StudioApp />);
    expect(await screen.findByTestId('mode-toggle-architect')).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByRole('button', { name: /sparql workbench/i })).toBeInTheDocument();
  });

  it('supports recursive Level-1 DomainConcept drill-down (All Capabilities / Commerce / Billing / checkout.rs / charge_card) and View Components', async () => {
    const user = userEvent.setup();

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/pm-repo' }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        const parsed = new URL(url, 'http://localhost');
        const level = parsed.searchParams.get('level');
        const parent = parsed.searchParams.get('parent');
        if (level === '1' && !parent) {
          return new Response(JSON.stringify(explorerLevel1Root()), { status: 200 });
        }
        if (level === '1' && parent === 'urn:grafr:concept:commerce') {
          return new Response(JSON.stringify(explorerSubConcepts()), { status: 200 });
        }
        if (level === '2' && parent === 'urn:grafr:concept:billing') {
          return new Response(JSON.stringify(explorerBillingModules()), { status: 200 });
        }
        if (level === '2' && parent === 'urn:grafr:concept:commerce') {
          return new Response(JSON.stringify(explorerBillingModules()), { status: 200 });
        }
        if (level === '3' && parent === 'urn:grafr:entity:src/checkout.rs') {
          return new Response(JSON.stringify(explorerCheckoutEntities()), { status: 200 });
        }
      }
      if (url.startsWith('/api/v1/graph/neighborhood')) {
        return new Response(
          JSON.stringify(emptyNeighborhood('urn:grafr:entity:src/checkout.rs#charge_card')),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);

    // Level 1 root -> Commerce (has_child_concepts: true) stays at level 1
    const commerceCard = await screen.findByTestId('c4-node-urn:grafr:concept:commerce');
    await user.click(within(commerceCard).getByRole('button', { name: 'Explore Inside' }));

    const breadcrumbs = screen.getByRole('navigation', { name: /c4 hierarchy/i });
    expect(await within(breadcrumbs).findByRole('button', { name: 'All Capabilities' })).toBeInTheDocument();
    expect(within(breadcrumbs).getByRole('button', { name: 'Commerce' })).toBeInTheDocument();
    expect(within(breadcrumbs).getByRole('button', { name: 'View Components' })).toBeInTheDocument();

    // Sub-capability Billing -> Level 2 checkout.rs
    const billingCard = await screen.findByTestId('c4-node-urn:grafr:concept:billing');
    await user.click(within(billingCard).getByRole('button', { name: 'Explore Inside' }));
    expect(await within(breadcrumbs).findByRole('button', { name: 'Billing' })).toBeInTheDocument();

    // Level 2 checkout.rs -> Level 3 charge_card
    const checkoutCard = await screen.findByTestId('c4-node-urn:grafr:entity:src/checkout.rs');
    await user.click(within(checkoutCard).getByRole('button', { name: 'Explore Inside' }));
    expect(await within(breadcrumbs).findByRole('button', { name: 'checkout.rs' })).toBeInTheDocument();

    const fnCard = await screen.findByTestId('c4-node-urn:grafr:entity:src/checkout.rs#charge_card');
    expect(within(fnCard).getByText('Function')).toBeInTheDocument();
    await user.click(within(fnCard).getByRole('button', { name: 'Details' }));
    expect(await screen.findByTestId('explorer-inspector')).toHaveTextContent(
      /charges the customer payment card/i,
    );

    // Jump back to Commerce and verify "View Components" enters level 2 directly
    await user.click(within(breadcrumbs).getByRole('button', { name: 'Commerce' }));
    const viewComponentsBtn = await within(breadcrumbs).findByRole('button', {
      name: 'View Components',
    });
    await user.click(viewComponentsBtn);
    expect(
      await screen.findByTestId('c4-node-urn:grafr:entity:src/checkout.rs'),
    ).toBeInTheDocument();
  });

  it('GlobalSearchBar queries /api/v1/graph/search and clicking a function hit jumps to Level 3 and opens ExplorerInspector', async () => {
    const user = userEvent.setup();
    const searchUrls: string[] = [];

    const searchPayload: GraphSearchResponse = {
      query: 'charge',
      scope: 'all',
      total_matches: 2,
      results: [
        {
          id: 'urn:grafr:concept:billing',
          kind: 'domain_concept',
          display_name: 'Billing',
          label: 'Billing',
          summary: 'Processes customer charges.',
          navigation_level: 1,
          badges: ['curated'],
          match_reason: 'Summary matches "charge"',
        },
        {
          id: 'urn:grafr:entity:src/checkout.rs#charge_card',
          kind: 'callable',
          entity_kind: 'Callable',
          display_name: 'charge_card',
          label: 'charge_card',
          summary: 'Charges the customer payment card.',
          summary_source: 'docstring',
          repo_path: 'src/checkout.rs',
          navigation_level: 3,
          parent_concept_iri: 'urn:grafr:concept:billing',
          parent_concept_label: 'Billing',
          parent_module_iri: 'urn:grafr:entity:src/checkout.rs',
          parent_module_label: 'checkout.rs',
          badges: ['curated'],
          match_reason: 'Name matches "charge"',
        },
      ],
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/pm-repo' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/search')) {
        searchUrls.push(url);
        return new Response(JSON.stringify(searchPayload), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        const parsed = new URL(url, 'http://localhost');
        if (parsed.searchParams.get('level') === '3') {
          return new Response(JSON.stringify(explorerCheckoutEntities()), { status: 200 });
        }
        return new Response(JSON.stringify(explorerLevel1Root()), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/neighborhood')) {
        return new Response(
          JSON.stringify(emptyNeighborhood('urn:grafr:entity:src/checkout.rs#charge_card')),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);
    const input = await screen.findByTestId('global-search-input');
    await user.type(input, 'charge');

    const dropdown = await screen.findByTestId('global-search-results');
    expect(await within(dropdown).findByText('Capabilities')).toBeInTheDocument();
    expect(within(dropdown).getByText('Functions & APIs')).toBeInTheDocument();
    expect(searchUrls[0]).toContain('q=charge');
    expect(searchUrls[0]).toContain('scope=all');

    await user.click(within(dropdown).getByRole('option', { name: /charge_card/i }));

    const inspector = await screen.findByTestId('explorer-inspector');
    expect(within(inspector).getByRole('heading', { name: 'charge_card' })).toBeInTheDocument();
    expect(screen.queryByTestId('global-search-results')).not.toBeInTheDocument();

    const breadcrumbs = screen.getByRole('navigation', { name: /c4 hierarchy/i });
    expect(within(breadcrumbs).getByText('charge_card')).toBeInTheDocument();
    expect(within(breadcrumbs).getByRole('button', { name: 'checkout.rs' })).toBeInTheDocument();
  });

  it('ExplorerInspector loads Flow Trace (+ opens Flow Canvas), Blast Radius, and Code Peek lazily', async () => {
    const user = userEvent.setup();

    const flowPayload: FlowGraphResponse = {
      focal_iri: 'urn:grafr:entity:src/checkout.rs#charge_card',
      focal_label: 'charge_card',
      direction: 'both',
      depth: 2,
      include_heuristic: false,
      total_visible_items: 5,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      nodes: [
        {
          id: 'urn:grafr:entity:src/api.rs#submit_order',
          kind: 'endpoint',
          entity_kind: 'Endpoint',
          label: 'submit_order',
          display_name: 'POST /orders',
          summary: 'Receives order submissions from web checkout.',
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 0,
          badges: ['curated'],
          step_distance: -1,
        },
        {
          id: 'urn:grafr:entity:src/checkout.rs#charge_card',
          kind: 'callable',
          entity_kind: 'Callable',
          label: 'charge_card',
          display_name: 'charge_card',
          summary: 'Charges the customer payment card.',
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 0,
          badges: ['curated'],
          step_distance: 0,
        },
        {
          id: 'urn:grafr:entity:src/ledger.rs#record_entry',
          kind: 'callable',
          entity_kind: 'Callable',
          label: 'record_entry',
          display_name: 'record_entry',
          summary: 'Writes accounting ledger line item.',
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 0,
          badges: ['curated'],
          step_distance: 1,
        },
      ],
      edges: [
        {
          id: 'flow:1',
          source: 'urn:grafr:entity:src/api.rs#submit_order',
          target: 'urn:grafr:entity:src/checkout.rs#charge_card',
          kind: 'calls',
          confidence: 'resolved',
          weight: 1,
          verb_label: 'calls',
        },
        {
          id: 'flow:2',
          source: 'urn:grafr:entity:src/checkout.rs#charge_card',
          target: 'urn:grafr:entity:src/ledger.rs#record_entry',
          kind: 'calls',
          confidence: 'resolved',
          weight: 1,
          verb_label: 'records in',
        },
      ],
      upstream_steps: [
        {
          node_id: 'urn:grafr:entity:src/api.rs#submit_order',
          display_name: 'POST /orders',
          kind: 'endpoint',
          distance: 1,
          summary: 'Receives order submissions from web checkout.',
          via_verb: 'calls',
        },
      ],
      downstream_steps: [
        {
          node_id: 'urn:grafr:entity:src/ledger.rs#record_entry',
          display_name: 'record_entry',
          kind: 'callable',
          distance: 1,
          summary: 'Writes accounting ledger line item.',
          via_verb: 'calls',
        },
      ],
    };

    const impactPayload: ImpactAnalysisResponse = {
      target_iri: 'urn:grafr:entity:src/checkout.rs#charge_card',
      target_label: 'charge_card',
      target_kind: 'callable',
      risk_level: 'high',
      risk_summary: 'Changes here affect customer checkout and accounting records.',
      direct_caller_count: 1,
      transitive_caller_count: 3,
      affected_capabilities: [
        {
          concept_iri: 'urn:grafr:concept:billing',
          label: 'Billing',
          definition: 'Customer payments and receipts.',
          affected_entity_count: 2,
        },
      ],
      affected_endpoints: [
        {
          entity_iri: 'urn:grafr:entity:src/api.rs#submit_order',
          display_name: 'POST /orders',
          entity_kind: 'Endpoint',
          repo_path: 'src/api.rs',
          summary: 'Order creation API.',
          contract_keys: ['http:POST /orders'],
        },
      ],
      affected_modules: [
        {
          module_iri: 'urn:grafr:entity:src/api.rs',
          repo_path: 'src/api.rs',
          affected_entity_count: 1,
        },
      ],
      direct_callers: [
        {
          entity_iri: 'urn:grafr:entity:src/api.rs#submit_order',
          display_name: 'POST /orders',
          entity_kind: 'Endpoint',
          repo_path: 'src/api.rs',
          contract_keys: [],
        },
      ],
      applicable_invariants: [
        {
          shape_iri: 'urn:grafr:shape:no-cycles',
          relative_file: '.grafr/shapes/no-circular.ttl',
          target_classes: ['Module'],
          messages: ['Components must not depend on each other in a cycle.'],
        },
      ],
    };

    const sourcePayload: EntitySourceResponse = {
      iri: 'urn:grafr:entity:src/checkout.rs#charge_card',
      repo_path: 'src/checkout.rs',
      language: 'rust',
      start_line: 8,
      end_line: 12,
      highlight_start_line: 9,
      highlight_end_line: 11,
      snippet: '// helper\npub fn charge_card(amount: u64) {\n    gateway.send(amount);\n}\n// end',
      truncated: false,
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/pm-repo' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        const parsed = new URL(url, 'http://localhost');
        const level = parsed.searchParams.get('level');
        if (level === '1') {
          return new Response(JSON.stringify(explorerSubConcepts()), { status: 200 });
        }
        if (level === '2') {
          return new Response(JSON.stringify(explorerBillingModules()), { status: 200 });
        }
        return new Response(JSON.stringify(explorerCheckoutEntities()), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/flow')) {
        return new Response(JSON.stringify(flowPayload), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/impact')) {
        return new Response(JSON.stringify(impactPayload), { status: 200 });
      }
      if (url.startsWith('/api/v1/entity/source')) {
        return new Response(JSON.stringify(sourcePayload), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/neighborhood')) {
        return new Response(
          JSON.stringify(emptyNeighborhood('urn:grafr:entity:src/checkout.rs#charge_card')),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);
    const billingCard = await screen.findByTestId('c4-node-urn:grafr:concept:billing');
    await user.click(within(billingCard).getByRole('button', { name: 'Explore Inside' }));
    const modCard = await screen.findByTestId('c4-node-urn:grafr:entity:src/checkout.rs');
    await user.click(within(modCard).getByRole('button', { name: 'Explore Inside' }));
    const fnCard = await screen.findByTestId('c4-node-urn:grafr:entity:src/checkout.rs#charge_card');
    await user.click(within(fnCard).getByRole('button', { name: 'Details' }));

    const inspector = await screen.findByTestId('explorer-inspector');

    // Blast Radius tab
    await user.click(within(inspector).getByRole('tab', { name: 'Blast Radius' }));
    expect(await within(inspector).findByText('High Risk')).toBeInTheDocument();
    expect(within(inspector).getByText(/customer checkout and accounting/i)).toBeInTheDocument();
    expect(within(inspector).getByText(/components must not depend on each other/i)).toBeInTheDocument();

    // Code Peek tab
    await user.click(within(inspector).getByRole('tab', { name: 'Code Peek' }));
    const snippet = await within(inspector).findByTestId('code-peek-snippet');
    expect(snippet).toHaveTextContent('pub fn charge_card(amount: u64)');
    expect(snippet.querySelectorAll('.code-line-highlight')).toHaveLength(3);

    // Flow Trace tab + Open Flow Map on Canvas
    await user.click(within(inspector).getByRole('tab', { name: 'Flow Trace' }));
    expect(await within(inspector).findByText('POST /orders')).toBeInTheDocument();
    expect(within(inspector).getByText('record_entry')).toBeInTheDocument();
    await user.click(within(inspector).getByRole('button', { name: /open flow map on canvas/i }));

    const flowBanner = await screen.findByTestId('flow-view-banner');
    expect(flowBanner).toHaveTextContent(/flow around charge_card/i);
    const upstreamNode = await screen.findByTestId(
      'c4-node-urn:grafr:entity:src/api.rs#submit_order',
    );
    expect(upstreamNode).toHaveAttribute('data-flow-role', 'upstream');

    await user.click(within(flowBanner).getByRole('button', { name: 'Back to Map' }));
    expect(screen.queryByTestId('flow-view-banner')).not.toBeInTheDocument();
  });

  it('ChangeRequestComposer authors micro & macro requests without raw IRIs, loads /api/v1/plan/brief, and completes on verification', async () => {
    const user = userEvent.setup();
    const mutations: PlanMutateRequest[] = [];
    let currentPlan: ReconciliationPlanReport = emptyPlan();

    const briefPayload: PlanBriefResponse = {
      active: true,
      total_operations: 2,
      satisfied_count: 1,
      unsatisfied_count: 1,
      scope_summary: 'Retry transient errors in charge_card and decouple Billing from Legacy.',
      affected_capabilities: ['Billing'],
      affected_modules: ['src/checkout.rs'],
      agent_prompt: 'Implement retry logic in charge_card without calling src/legacy.rs.',
      markdown_spec: '# Change Spec\n- Retry once on timeout',
    };

    const passingReport: VerificationReport = {
      passed: true,
      worktree: '/tmp/pm-repo',
      baseline: 'HEAD',
      include_heuristic: false,
      governance: {
        passed: true,
        baseline: 'HEAD',
        allow_governance_edits: true,
        authorized_realized_by_count: 0,
        violations: [],
      },
      semantic_gate: {
        passed: true,
        skipped: false,
        shapes_files: [],
        include_heuristic: false,
        filtered_heuristic_relations: 0,
        change_plan_operations: 2,
        unsatisfied_plan_operations: [],
        violations: [],
      },
      behavioral_gate: {
        passed: true,
        skipped: false,
        trusted: true,
        trust_status: 'trusted',
        configured_commands: 1,
        results: [],
      },
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/pm-repo' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(explorerCheckoutEntities()), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/search')) {
        const resp: GraphSearchResponse = {
          query: 'legacy',
          scope: 'all',
          total_matches: 1,
          results: [
            {
              id: 'urn:grafr:entity:src/legacy.rs',
              kind: 'module',
              entity_kind: 'Module',
              display_name: 'legacy.rs',
              label: 'src/legacy.rs',
              navigation_level: 2,
              badges: [],
              match_reason: 'Name matches "legacy"',
            },
          ],
        };
        return new Response(JSON.stringify(resp), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/impact')) {
        const impact: ImpactAnalysisResponse = {
          target_iri: 'urn:grafr:entity:src/checkout.rs#charge_card',
          target_label: 'charge_card',
          target_kind: 'callable',
          risk_level: 'medium',
          risk_summary: 'Moderate impact within Billing.',
          direct_caller_count: 1,
          transitive_caller_count: 1,
          affected_capabilities: [],
          affected_endpoints: [],
          affected_modules: [],
          direct_callers: [],
          applicable_invariants: [],
        };
        return new Response(JSON.stringify(impact), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/neighborhood')) {
        return new Response(
          JSON.stringify(emptyNeighborhood('urn:grafr:entity:src/checkout.rs#charge_card')),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan/brief')) {
        return new Response(JSON.stringify(briefPayload), { status: 200 });
      }
      if (url === '/api/v1/plan/mutate' && init?.method === 'POST') {
        const req = JSON.parse(String(init.body)) as PlanMutateRequest;
        mutations.push(req);
        if (req.action === 'complete') {
          currentPlan = emptyPlan();
        } else {
          currentPlan = {
            ...currentPlan,
            active: true,
            all_satisfied: false,
            total_operations: currentPlan.total_operations + 1,
            unsatisfied_count: currentPlan.unsatisfied_count + 1,
            unsatisfied_operations: [
              ...currentPlan.unsatisfied_operations,
              {
                operation_iri: `urn:grafr:plan:op-${mutations.length}`,
                kind: req.action === 'intent_spec' ? 'intent_spec' : 'forbid_relation',
                satisfied: false,
                message:
                  req.action === 'intent_spec'
                    ? req.intent_prompt
                    : 'Remove dependency on legacy.rs',
              },
            ],
          };
        }
        return new Response(JSON.stringify({ outcome: {}, plan: currentPlan }), { status: 200 });
      }
      if (url === '/api/v1/verify/run' && init?.method === 'POST') {
        return new Response(JSON.stringify(passingReport), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(currentPlan), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);
    const fnCard = await screen.findByTestId('c4-node-urn:grafr:entity:src/checkout.rs#charge_card');
    await user.click(within(fnCard).getByRole('button', { name: 'Details' }));
    const inspector = await screen.findByTestId('explorer-inspector');
    await user.click(within(inspector).getByRole('button', { name: 'Request Change Here' }));

    const composer = await screen.findByTestId('change-request-composer');
    expect(within(composer).getByText(/micro scope: charge_card/i)).toBeInTheDocument();
    expect(await within(composer).findByText('Medium Risk')).toBeInTheDocument();

    // Micro behavior change
    await user.type(
      within(composer).getByPlaceholderText(/retry card authorization/i),
      'Retry once on transient network timeout',
    );
    await user.click(within(composer).getByRole('button', { name: 'Add Behavior Change' }));

    await waitFor(() => {
      expect(mutations[0]).toEqual({
        action: 'intent_spec',
        target_entity: 'urn:grafr:entity:src/checkout.rs#charge_card',
        bound_concept: undefined,
        intent_prompt: 'Retry once on transient network timeout',
      });
    });

    // Macro decouple using searchable target picker (no raw IRI typed!)
    await user.click(within(composer).getByRole('tab', { name: 'Connect' }));
    await user.click(within(composer).getByRole('button', { name: 'Decouple' }));
    await user.type(
      within(composer).getByLabelText(/target area/i),
      'legacy',
    );
    await user.click(await within(composer).findByRole('button', { name: /legacy\.rs/i }));
    await user.click(within(composer).getByRole('button', { name: 'Add Decouple Rule' }));

    await waitFor(() => {
      expect(mutations[1]).toEqual({
        action: 'forbid_relation',
        source: 'urn:grafr:entity:src/checkout.rs#charge_card',
        target: 'urn:grafr:entity:src/legacy.rs',
        relation_kind: 'dependsOn',
        intent_prompt: undefined,
      });
    });

    // Agent handoff brief appears
    const handoff = await within(composer).findByTestId('agent-handoff-section');
    expect(within(handoff).getByTestId('plan-brief-agent-prompt')).toHaveTextContent(
      'Implement retry logic in charge_card',
    );
    expect(within(handoff).getByTestId('plan-brief-markdown-spec')).toHaveTextContent(
      'Retry once on timeout',
    );

    // Verify & Complete
    await user.click(within(composer).getByRole('button', { name: 'Run Checks' }));
    expect(await within(composer).findByText(/checks passed — ready to approve/i)).toBeInTheDocument();
    await user.click(within(composer).getByRole('button', { name: /approve & complete/i }));
    await waitFor(() => {
      expect(mutations[2]).toEqual({
        action: 'complete',
        force: false,
        include_heuristic: false,
      });
    });
  });

  it('shows dismissible onboarding banner when Level 1 contains only unmapped_cluster nodes and opens capability map generator', async () => {
    const user = userEvent.setup();
    const unmappedOnly: HierarchyResponse = {
      level: 1,
      lens: 'domain',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 1,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:cluster:src',
          kind: 'unmapped_cluster',
          label: 'src/',
          display_name: 'src',
          drilldown_parent: 'urn:grafr:cluster:src',
          in_parent_scope: true,
          member_module_count: 4,
          member_entity_count: 12,
          badges: [],
        },
      ],
      edges: [],
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/unmapped-repo' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(unmappedOnly), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);
    const banner = await screen.findByTestId('explorer-onboarding-banner');
    await user.click(
      within(banner).getByRole('button', { name: /generate business capability map/i }),
    );
    expect(await screen.findByTestId('semantic-curation-drawer')).toBeInTheDocument();

    await user.click(within(banner).getByRole('button', { name: 'Dismiss' }));
    expect(screen.queryByTestId('explorer-onboarding-banner')).not.toBeInTheDocument();
  });

  it('clears SPARQL highlights when switching from Architect Mode to Explorer Mode and keeps them cleared on return', async () => {
    const user = userEvent.setup();
    window.history.replaceState(null, '', '/?mode=architect');

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/sparql-clear-repo' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      if (url === '/api/v1/sparql' && init?.method === 'POST') {
        return new Response(
          JSON.stringify({
            kind: 'select',
            head: { vars: ['ent'] },
            results: { bindings: [] },
            matched_iris: ['urn:grafr:concept:orders'],
          }),
          { status: 200 },
        );
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);

    await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    await user.click(screen.getByRole('button', { name: /sparql workbench/i }));
    const sparqlDrawer = await screen.findByTestId('sparql-workbench-drawer');
    await user.click(within(sparqlDrawer).getByRole('button', { name: /execute sparql/i }));

    await waitFor(() => {
      expect(screen.getByTestId('c4-node-urn:grafr:concept:orders')).toHaveAttribute(
        'data-sparql-highlighted',
        'true',
      );
    });

    await user.click(screen.getByTestId('mode-toggle-explorer'));
    expect(screen.getByTestId('c4-node-urn:grafr:concept:orders')).toHaveAttribute(
      'data-sparql-highlighted',
      'false',
    );
    await waitFor(() => {
      expect(screen.getByTestId('c4-node-urn:grafr:concept:orders')).toHaveAttribute(
        'data-sparql-highlighted',
        'false',
      );
    });

    await user.click(screen.getByTestId('mode-toggle-architect'));
    expect(screen.getByTestId('c4-node-urn:grafr:concept:orders')).toHaveAttribute(
      'data-sparql-highlighted',
      'false',
    );
    await waitFor(() => {
      expect(screen.getByTestId('c4-node-urn:grafr:concept:orders')).toHaveAttribute(
        'data-sparql-highlighted',
        'false',
      );
    });
  });

  it('auto-unwraps single root, scopes Level 2 neighbors behind toggle, uses 204px Explorer cards, and does not refetch plan on node selection', async () => {
    const user = userEvent.setup();
    window.history.replaceState(null, '', '/');

    const hierarchyUrls: string[] = [];
    let planFetchCount = 0;

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/explorer-ergonomics' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan')) {
        planFetchCount += 1;
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/neighborhood')) {
        return new Response(
          JSON.stringify({
            iri: 'urn:grafr:concept:orders',
            resolved_target_kind: 'domain_concept',
            hops: 1,
            include_heuristic: false,
            seed_entities: [],
            entities: [],
            external_symbols: [],
            relations: [],
            contract_links: [],
            inbound_callers: [],
            domain_concepts: [],
            active_change_operations: [],
            shacl_violations: [],
            badges_by_iri: {},
          }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        hierarchyUrls.push(url);
        if (url.includes('level=2')) {
          return new Response(
            JSON.stringify({
              level: 2,
              lens: 'domain',
              parent: 'urn:grafr:concept:orders',
              include_heuristic: false,
              include_utilities: false,
              total_visible_items: 1,
              truncated: false,
              hidden_node_count: 0,
              hidden_edge_count: 0,
              filtered_utility_count: 0,
              nodes: [
                {
                  id: 'urn:grafr:entity:src/orders.rs',
                  kind: 'module',
                  entity_kind: 'Module',
                  label: 'src/orders.rs',
                  display_name: 'Orders',
                  drilldown_parent: 'urn:grafr:entity:src/orders.rs',
                  in_parent_scope: true,
                  member_module_count: 1,
                  member_entity_count: 2,
                  badges: [],
                },
              ],
              edges: [],
            }),
            { status: 200 },
          );
        }
        return new Response(
          JSON.stringify({
            ...sampleLevel1Hierarchy(),
            unwrapped_root_id: 'urn:grafr:concept:platform',
            unwrapped_root_label: 'Platform Root',
          }),
          { status: 200 },
        );
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    const layoutRes = await computeDeterministicC4Layout({
      level: 1,
      mode: 'explorer',
      nodes: sampleLevel1Hierarchy().nodes,
      edges: sampleLevel1Hierarchy().edges,
      serverTruncated: false,
      serverHiddenNodes: 0,
      serverHiddenEdges: 0,
      plan: null,
      highlightedIris: new Set(),
      selectedNodeId: null,
      onDrillDown: () => {},
      onInspect: () => {},
    });
    expect(layoutRes.nodes[0]?.height).toBe(204);

    render(<StudioApp />);

    expect(await screen.findByTestId('unwrapped-root-pill')).toHaveTextContent(
      'Inside: Platform Root',
    );
    expect(hierarchyUrls.some((u) => u.includes('auto_unwrap_single_root=true'))).toBe(true);

    const planCountAfterLoad = planFetchCount;
    const ordersNode = await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    await user.click(within(ordersNode).getByRole('button', { name: 'Details' }));
    await screen.findByTestId('explorer-inspector');
    expect(planFetchCount).toBe(planCountAfterLoad);

    await user.click(within(ordersNode).getByRole('button', { name: 'Explore Inside' }));
    await waitFor(() => {
      expect(
        hierarchyUrls.some((u) => u.includes('level=2') && u.includes('include_neighbors=false')),
      ).toBe(true);
    });

    const neighborToggle = screen.getByRole('checkbox', { name: /show connected neighbors/i });
    await user.click(neighborToggle);
    await waitFor(() => {
      expect(
        hierarchyUrls.some((u) => u.includes('level=2') && !u.includes('include_neighbors=false')),
      ).toBe(true);
    });
  });

  it('toggles Show Tests & Fixtures in both Explorer and Architect modes', async () => {
    const user = userEvent.setup();
    const hierarchyUrls: string[] = [];

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/tests-toggle' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        hierarchyUrls.push(url);
        return new Response(
          JSON.stringify({
            ...sampleLevel1Hierarchy(),
            include_tests: url.includes('include_tests=true'),
            filtered_test_count: url.includes('include_tests=true') ? 0 : 2,
          }),
          { status: 200 },
        );
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);

    const explorerToggle = await screen.findByRole('checkbox', {
      name: /show tests & fixtures/i,
    });
    expect(explorerToggle).not.toBeChecked();
    await waitFor(() => {
      expect(hierarchyUrls.length).toBeGreaterThan(0);
    });
    expect(hierarchyUrls.every((u) => !u.includes('include_tests=true'))).toBe(true);

    await user.click(explorerToggle);
    await waitFor(() => {
      expect(hierarchyUrls.some((u) => u.includes('include_tests=true'))).toBe(true);
    });

    await user.click(screen.getByTestId('mode-toggle-architect'));
    const architectToggle = await screen.findByRole('checkbox', {
      name: /show tests & fixtures/i,
    });
    expect(architectToggle).toBeChecked();

    hierarchyUrls.length = 0;
    await user.click(architectToggle);
    await waitFor(() => {
      expect(hierarchyUrls.length).toBeGreaterThan(0);
    });
    expect(hierarchyUrls.every((u) => !u.includes('include_tests=true'))).toBe(true);
  });

  it('does not re-run ELK layout when applying or clearing SPARQL highlights', async () => {
    const user = userEvent.setup();
    clearLayoutPositionCache();
    window.localStorage.setItem('grafr_studio_mode', 'architect');

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/sparql-perf' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url === '/api/v1/sparql') {
        const res: SparqlResponse = {
          kind: 'select',
          head: { vars: ['concept'] },
          results: {
            bindings: [
              {
                concept: { type: 'uri', value: 'urn:grafr:concept:orders' },
              },
            ],
          },
          matched_iris: ['urn:grafr:concept:orders'],
        };
        return new Response(JSON.stringify(res), { status: 200 });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);
    const ordersNode = await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    expect(ordersNode).toHaveAttribute('data-sparql-highlighted', 'false');
    const runsAfterLoad = getLayoutRunCount();
    expect(runsAfterLoad).toBeGreaterThan(0);

    await user.click(screen.getByRole('button', { name: 'SPARQL Workbench' }));
    const executeBtn = await screen.findByRole('button', { name: 'Execute SPARQL' });
    await user.click(executeBtn);

    await waitFor(() => {
      expect(screen.getByTestId('c4-node-urn:grafr:concept:orders')).toHaveAttribute(
        'data-sparql-highlighted',
        'true',
      );
    });
    expect(getLayoutRunCount()).toBe(runsAfterLoad);

    const clearBtn = await screen.findByRole('button', { name: /Clear Highlights \(1\)/i });
    await user.click(clearBtn);

    await waitFor(() => {
      expect(screen.getByTestId('c4-node-urn:grafr:concept:orders')).toHaveAttribute(
        'data-sparql-highlighted',
        'false',
      );
    });
    expect(getLayoutRunCount()).toBe(runsAfterLoad);
  });

  it('coalesces a back-to-back WS burst (index_updated + bindings_relocated + drift_detected) into 1 hierarchy refetch', async () => {
    window.localStorage.setItem('grafr_studio_mode', 'architect');
    let hierarchyFetchCount = 0;

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/ws-coalesce' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        hierarchyFetchCount += 1;
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    await waitFor(() => {
      expect(FakeWebSocket.instances.length).toBeGreaterThan(0);
    });

    const fetchesBeforeBurst = hierarchyFetchCount;
    const ws = FakeWebSocket.instances[0]!;

    act(() => {
      ws.emitServerEvent('index_updated', 1, {});
      ws.emitServerEvent('bindings_relocated', 2, { relocated_entities: {} });
      ws.emitServerEvent('drift_detected', 3, { newly_drifted_bindings: [] });
    });

    await waitFor(() => {
      expect(hierarchyFetchCount).toBe(fetchesBeforeBurst + 1);
    });
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 120));
    });
    expect(hierarchyFetchCount).toBe(fetchesBeforeBurst + 1);
  });

  it('reuses client hierarchy and ELK layout caches across L1 -> L2 -> L1 breadcrumb navigation', async () => {
    const user = userEvent.setup();
    clearLayoutPositionCache();
    window.localStorage.setItem('grafr_studio_mode', 'architect');

    let l1Fetches = 0;
    let l2Fetches = 0;
    const l2Hierarchy: HierarchyResponse = {
      level: 2,
      lens: 'domain',
      parent: 'urn:grafr:concept:orders',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 1,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:entity:src/orders/mod.rs',
          kind: 'module',
          entity_kind: 'Module',
          label: 'src/orders/mod.rs',
          drilldown_parent: 'urn:grafr:entity:src/orders/mod.rs',
          in_parent_scope: true,
          repo_path: 'src/orders/mod.rs',
          language: 'rust',
          member_module_count: 1,
          member_entity_count: 2,
          badges: ['curated'],
        },
      ],
      edges: [],
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/nav-cache' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        if (url.includes('level=2')) {
          l2Fetches += 1;
          return new Response(JSON.stringify(l2Hierarchy), { status: 200 });
        }
        l1Fetches += 1;
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      return new Response(JSON.stringify({ error: 'not_found' }), { status: 404 });
    });

    render(<StudioApp />);
    const ordersNode = await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    expect(l1Fetches).toBe(1);
    const runsAfterL1 = getLayoutRunCount();

    await user.click(within(ordersNode).getByRole('button', { name: 'Drill Down' }));
    await screen.findByTestId('c4-node-urn:grafr:entity:src/orders/mod.rs');
    expect(l2Fetches).toBe(1);
    const runsAfterL2 = getLayoutRunCount();
    expect(runsAfterL2).toBe(runsAfterL1 + 1);

    // Navigate back to L1 via breadcrumb -> 0 extra fetches & 0 extra ELK runs
    await user.click(screen.getByRole('button', { name: 'Level 1: Clusters' }));
    const ordersAgain = await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    expect(l1Fetches).toBe(1);
    expect(l2Fetches).toBe(1);
    expect(getLayoutRunCount()).toBe(runsAfterL2);

    // Re-enter L2 -> 0 extra fetches & 0 extra ELK runs
    await user.click(within(ordersAgain).getByRole('button', { name: 'Drill Down' }));
    await screen.findByTestId('c4-node-urn:grafr:entity:src/orders/mod.rs');
    expect(l1Fetches).toBe(1);
    expect(l2Fetches).toBe(1);
    expect(getLayoutRunCount()).toBe(runsAfterL2);
  });

  it('expands dynamic card heights for multi-line titles, signatures, summaries, and wrapped badges without overlap', async () => {
    clearLayoutPositionCache();

    const compactNode = {
      id: 'urn:grafr:entity:src/a.rs',
      kind: 'module',
      entity_kind: 'Module',
      label: 'src/a.rs',
      in_parent_scope: true,
      member_module_count: 0,
      member_entity_count: 0,
      badges: [] as HealthBadge[],
    };

    const denseModuleNode = {
      id: 'urn:grafr:entity:crates/grafr-core/src/daemon/client.rs',
      kind: 'module',
      entity_kind: 'Module',
      label: 'crates/grafr-core/src/daemon/client.rs',
      signature: 'module crates/grafr-core/src/daemon/client.rs',
      in_parent_scope: true,
      member_module_count: 1,
      member_entity_count: 29,
      badges: ['inferred'] as HealthBadge[],
    };

    const multiBadgeNode = {
      ...denseModuleNode,
      id: 'urn:grafr:entity:crates/grafr-core/src/daemon/server.rs',
      label: 'crates/grafr-core/src/daemon/server.rs',
      signature: 'module crates/grafr-core/src/daemon/server.rs',
      summary:
        'Coordinates authenticated loopback requests, watches files on disk, and fans out live graph invalidation events.',
      badges: ['curated', 'pending_change', 'drifted', 'gate_failed'] as HealthBadge[],
    };

    const compactHeight = estimateC4NodeHeight({ node: compactNode, mode: 'architect' });
    const denseHeight = estimateC4NodeHeight({ node: denseModuleNode, mode: 'architect' });
    const multiBadgeHeight = estimateC4NodeHeight({ node: multiBadgeNode, mode: 'architect' });
    const explorerMultiBadgeHeight = estimateC4NodeHeight({
      node: multiBadgeNode,
      mode: 'explorer',
    });

    expect(compactHeight).toBe(148);
    expect(denseHeight).toBeGreaterThan(compactHeight);
    expect(multiBadgeHeight).toBeGreaterThan(denseHeight);
    expect(explorerMultiBadgeHeight).toBeGreaterThan(204);

    const c4Res = await computeDeterministicC4Layout({
      level: 2,
      mode: 'architect',
      nodes: [denseModuleNode, multiBadgeNode],
      edges: [
        {
          id: 'edge:depends_on:client->server',
          source: denseModuleNode.id,
          target: multiBadgeNode.id,
          kind: 'depends_on',
          confidence: 'resolved',
          weight: 1,
        },
      ],
      serverTruncated: false,
      serverHiddenNodes: 0,
      serverHiddenEdges: 0,
      plan: null,
      highlightedIris: new Set(),
      selectedNodeId: null,
      onDrillDown: () => {},
      onInspect: () => {},
    });

    const sourceNode = c4Res.nodes.find((n) => n.id === denseModuleNode.id)!;
    const targetNode = c4Res.nodes.find((n) => n.id === multiBadgeNode.id)!;
    expect(sourceNode.height).toBe(denseHeight);
    expect(targetNode.height).toBe(multiBadgeHeight);
    expect(sourceNode.handles?.find((h) => h.type === 'source')?.y).toBe(denseHeight - 8);
    expect(targetNode.handles?.find((h) => h.type === 'source')?.y).toBe(multiBadgeHeight - 8);
    expect(targetNode.position.y).toBeGreaterThanOrEqual(sourceNode.position.y + sourceNode.height!);

    const flowRes = await computeDeterministicFlowLayout({
      nodes: [
        { ...denseModuleNode, step_distance: 0 },
        { ...multiBadgeNode, step_distance: 1 },
      ],
      edges: [
        {
          id: 'edge:depends_on:client->server',
          source: denseModuleNode.id,
          target: multiBadgeNode.id,
          kind: 'depends_on',
          confidence: 'resolved',
          weight: 1,
          verb_label: 'uses',
        },
      ],
      focalIri: denseModuleNode.id,
      mode: 'explorer',
      serverTruncated: false,
      serverHiddenNodes: 0,
      serverHiddenEdges: 0,
      plan: null,
      selectedNodeId: null,
      onDrillDown: () => {},
      onInspect: () => {},
    });

    const flowTarget = flowRes.nodes.find((n) => n.id === multiBadgeNode.id)!;
    expect(flowTarget.height).toBe(explorerMultiBadgeHeight);
    const expectedFlowHandleY = Math.round(flowTarget.height! / 2 - 4);
    expect(flowTarget.handles?.find((h) => h.type === 'target')?.y).toBe(expectedFlowHandleY);
    expect(flowTarget.handles?.find((h) => h.type === 'source')?.y).toBe(expectedFlowHandleY);
  });
});

describe('Milestone M5: Plan Draft Review, Visual Diff Overlay, Plain-English Diagnostics & Test Traceability', () => {
  const originalWebSocket = globalThis.WebSocket;

  beforeEach(() => {
    FakeWebSocket.instances = [];
    globalThis.WebSocket = FakeWebSocket as unknown as typeof WebSocket;
    window.localStorage.clear();
    window.history.replaceState(null, '', '/');
  });

  afterEach(() => {
    vi.restoreAllMocks();
    window.localStorage.clear();
    globalThis.WebSocket = originalWebSocket;
  });

  it('surfaces PlanDraftReviewCard on live plan_draft_updated WS event and supports Approve Plan & Discard Draft', async () => {
    const user = userEvent.setup();
    let hasDraft = false;
    let approvedReplaceActive: boolean | null = null;
    let discardedCalled = false;

    const draftPayload = (): PlanDraftStatusResponse => ({
      has_draft: hasDraft,
      agent_id: hasDraft ? 'urn:grafr:agent:mcp:claude-coder' : null,
      draft_quad_count: hasDraft ? 12 : 0,
      plan: {
        active: hasDraft,
        all_satisfied: false,
        structural_satisfied: false,
        include_heuristic: false,
        total_operations: hasDraft ? 2 : 0,
        satisfied_count: 0,
        unsatisfied_count: hasDraft ? 2 : 0,
        operations: hasDraft
          ? [
              {
                operation_iri: 'urn:grafr:plan:op1',
                kind: 'scope_fence',
                satisfied: true,
                message: 'Restrict edits to src/billing/',
                allowed_prefixes: ['src/billing/'],
                frozen_prefixes: ['src/auth/'],
              },
              {
                operation_iri: 'urn:grafr:plan:op2',
                kind: 'require_entity',
                satisfied: false,
                message: 'Add Callable issue_refund in src/billing/refunds.rs',
                repo_path: 'src/billing/refunds.rs',
                qualified_name: 'issue_refund',
              },
            ]
          : [],
      },
      simulation: hasDraft
        ? ({
            predicted_passed: true,
            new_violations: [],
            preexisting_violation_count: 0,
            risk_level: 'medium',
            affected_capabilities: ['Billing'],
            affected_endpoints: ['urn:grafr:entity:src/api.rs#refund'],
            breaking_contract_warnings: [],
            edge_confidence_summary: {
              resolved_edges_in_slice: 9,
              heuristic_edges_in_slice: 1,
              resolved_percentage: 90,
            },
          } satisfies PlanSimulationReport)
        : null,
      friendly_violations: [],
    });

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input, init) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = init?.method ?? 'GET';

      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/m5-repo' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(sampleLevel1Hierarchy()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan/draft/approve') && method === 'POST') {
        const body = JSON.parse(String(init?.body ?? '{}')) as { replace_active?: boolean };
        approvedReplaceActive = Boolean(body.replace_active);
        hasDraft = false;
        return new Response(
          JSON.stringify({
            approved: true,
            plan: {
              ...emptyPlan(),
              active: true,
              all_satisfied: false,
              total_operations: 2,
              unsatisfied_count: 2,
            },
            friendly_violations: [],
          }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan/draft/discard') && method === 'POST') {
        discardedCalled = true;
        hasDraft = false;
        return new Response(JSON.stringify({ discarded: true }), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan/draft')) {
        return new Response(JSON.stringify(draftPayload()), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:concept:orders');
    expect(screen.queryByTestId('plan-draft-review-card')).not.toBeInTheDocument();

    // Wait for WS connection and emit `plan_draft_updated` from MCP coding agent
    await waitFor(() => {
      expect(FakeWebSocket.instances.length).toBeGreaterThan(0);
    });
    hasDraft = true;
    await act(async () => {
      FakeWebSocket.instances[0]!.emitServerEvent('plan_draft_updated', 1, { has_draft: true });
    });

    const card = await screen.findByTestId('plan-draft-review-card');
    expect(
      within(card).getByText(/Proposed Change Plan from claude-coder/i),
    ).toBeInTheDocument();
    expect(within(card).getByText(/2 operations/i)).toBeInTheDocument();
    const riskCard = within(card).getByTestId('preflight-risk-card');
    expect(within(riskCard).getByText('Medium Risk')).toBeInTheDocument();
    expect(within(riskCard).getByText('90% Resolved')).toBeInTheDocument();
    expect(within(riskCard).getByText(/Billing/)).toBeInTheDocument();
    expect(within(card).getByTestId('draft-scope-fence')).toHaveTextContent('src/billing/');

    // Discard Draft path
    await user.click(within(card).getByRole('button', { name: 'Discard Draft' }));
    await waitFor(() => {
      expect(discardedCalled).toBe(true);
      expect(screen.queryByTestId('plan-draft-review-card')).not.toBeInTheDocument();
    });

    // Re-emit draft and Approve Plan path
    hasDraft = true;
    await act(async () => {
      FakeWebSocket.instances[0]!.emitServerEvent('plan_draft_updated', 2, { has_draft: true });
    });
    const card2 = await screen.findByTestId('plan-draft-review-card');
    await user.click(within(card2).getByRole('button', { name: 'Approve Plan' }));
    await waitFor(() => {
      expect(approvedReplaceActive).toBe(false);
      expect(screen.queryByTestId('plan-draft-review-card')).not.toBeInTheDocument();
    });
  });

  it('toggles Review Changes vs. HEAD to overlay C4 diff badges and render Plan-vs-Reality Scorecard', async () => {
    const user = userEvent.setup();

    const level2Hierarchy: HierarchyResponse = {
      level: 2,
      lens: 'domain',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 4,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:entity:src/added.rs',
          kind: 'module',
          entity_kind: 'Module',
          label: 'src/added.rs',
          display_name: 'added.rs',
          repo_path: 'src/added.rs',
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 1,
          badges: ['curated'],
        },
        {
          id: 'urn:grafr:entity:src/changed.rs',
          kind: 'module',
          entity_kind: 'Module',
          label: 'src/changed.rs',
          display_name: 'changed.rs',
          repo_path: 'src/changed.rs',
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 1,
          badges: ['drifted'],
        },
        {
          id: 'urn:grafr:entity:src/removed.rs',
          kind: 'module',
          entity_kind: 'Module',
          label: 'src/removed.rs',
          display_name: 'removed.rs',
          repo_path: 'src/removed.rs',
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 1,
          badges: [],
        },
        {
          id: 'urn:grafr:entity:src/rogue.rs',
          kind: 'module',
          entity_kind: 'Module',
          label: 'src/rogue.rs',
          display_name: 'rogue.rs',
          repo_path: 'src/rogue.rs',
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 1,
          badges: ['gate_failed'],
        },
      ],
      edges: [],
    };

    const diffPayload: ArchitectureDiffReport = {
      baseline: 'HEAD',
      include_heuristic: false,
      has_head_commit: true,
      added_entities: [
        {
          entity_iri: 'urn:grafr:entity:src/added.rs#new_fn',
          entity_kind: 'Callable',
          repo_path: 'src/added.rs',
          qualified_name: 'new_fn',
          visibility: 'public',
        },
      ],
      removed_entities: [
        {
          entity_iri: 'urn:grafr:entity:src/removed.rs#old_fn',
          entity_kind: 'Callable',
          repo_path: 'src/removed.rs',
          qualified_name: 'old_fn',
          visibility: 'public',
        },
      ],
      interface_changed_entities: [
        {
          entity_iri: 'urn:grafr:entity:src/changed.rs#api_fn',
          entity_kind: 'Callable',
          repo_path: 'src/changed.rs',
          qualified_name: 'api_fn',
          old_fingerprint: 'blake3:old',
          new_fingerprint: 'blake3:new',
        },
      ],
      added_edges: [],
      removed_edges: [],
      out_of_scope_paths: ['src/rogue.rs'],
      undocumented_public_entities: [],
      newly_drifted_bindings: [],
      affected_capabilities: ['Order Management'],
      summary: {
        added_entity_count: 1,
        removed_entity_count: 1,
        interface_changed_count: 1,
        added_edge_count: 0,
        removed_edge_count: 0,
        out_of_scope_count: 1,
        undocumented_public_count: 0,
        newly_drifted_binding_count: 0,
        affected_capability_count: 1,
      },
    };

    const activePlan: ReconciliationPlanReport = {
      ...emptyPlan(),
      active: true,
      all_satisfied: false,
      total_operations: 1,
      satisfied_count: 0,
      unsatisfied_count: 1,
      unsatisfied_operations: [
        {
          operation_iri: 'urn:grafr:plan:req_test',
          kind: 'require_test',
          satisfied: false,
          message: 'Verify new_fn with unit tests',
          intent_verification_quality: 'advisory_no_evidence',
        },
      ],
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/m5-diff' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(level2Hierarchy), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/diff')) {
        return new Response(JSON.stringify(diffPayload), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan/draft')) {
        return new Response(JSON.stringify({ has_draft: false, draft_quad_count: 0, plan: { active: false, all_satisfied: true, structural_satisfied: true, include_heuristic: false, total_operations: 0, satisfied_count: 0, unsatisfied_count: 0, operations: [] }, friendly_violations: [] }), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(activePlan), { status: 200 });
      }
      if (url.startsWith('/api/v1/shapes')) {
        return new Response(JSON.stringify(defaultShapes()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:entity:src/added.rs');

    await user.click(screen.getByTestId('review-diff-toggle'));

    const drawer = await screen.findByTestId('review-diff-drawer');
    expect(within(drawer).getByTestId('review-diff-summary')).toHaveTextContent('+1 Added');
    expect(within(drawer).getByTestId('review-diff-summary')).toHaveTextContent(
      '~1 Interface Changed',
    );
    expect(within(drawer).getByTestId('review-diff-summary')).toHaveTextContent('-1 Removed');
    expect(within(drawer).getByTestId('review-diff-summary')).toHaveTextContent('!1 Out of Scope');
    expect(within(drawer).getByTestId('plan-vs-reality-scorecard')).toHaveTextContent(
      '0/1 Satisfied',
    );

    expect(
      await screen.findByTestId('diff-badge-urn:grafr:entity:src/added.rs'),
    ).toHaveTextContent('+ Added');
    expect(
      screen.getByTestId('diff-badge-urn:grafr:entity:src/changed.rs'),
    ).toHaveTextContent('~ Interface Changed');
    expect(
      screen.getByTestId('diff-badge-urn:grafr:entity:src/removed.rs'),
    ).toHaveTextContent('- Removed');
    expect(
      screen.getByTestId('diff-badge-urn:grafr:entity:src/rogue.rs'),
    ).toHaveTextContent('! Out of Scope');
  });

  it('renders plain-English FriendlyViolations with Code Peek link and test traceability badges in ExplorerInspector', async () => {
    const user = userEvent.setup();

    const l3Nodes: HierarchyResponse = {
      level: 3,
      lens: 'domain',
      include_heuristic: false,
      include_utilities: false,
      total_visible_items: 2,
      truncated: false,
      hidden_node_count: 0,
      hidden_edge_count: 0,
      filtered_utility_count: 0,
      nodes: [
        {
          id: 'urn:grafr:entity:src/api.rs#create_order',
          kind: 'endpoint',
          entity_kind: 'Endpoint',
          label: 'create_order',
          display_name: 'POST /orders',
          summary: 'Creates an order.',
          repo_path: 'src/api.rs',
          start_line: 14,
          end_line: 22,
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 0,
          linked_test_count: 8,
          badges: ['curated', 'gate_failed'],
        },
        {
          id: 'urn:grafr:entity:src/api.rs#health_check',
          kind: 'endpoint',
          entity_kind: 'Endpoint',
          label: 'health_check',
          display_name: 'GET /health',
          summary: 'Health check endpoint.',
          repo_path: 'src/api.rs',
          start_line: 30,
          end_line: 32,
          in_parent_scope: true,
          member_module_count: 0,
          member_entity_count: 0,
          linked_test_count: 0,
          badges: [],
        },
      ],
      edges: [],
    };

    const createOrderNb: NeighborhoodResponse = {
      iri: 'urn:grafr:entity:src/api.rs#create_order',
      resolved_target_kind: 'code_entity',
      hops: 1,
      include_heuristic: false,
      seed_entities: ['urn:grafr:entity:src/api.rs#create_order'],
      entities: [],
      external_symbols: [],
      relations: [],
      contract_links: [],
      inbound_callers: [],
      domain_concepts: [],
      active_change_operations: [],
      shacl_violations: [],
      friendly_violations: [
        {
          focus_node: 'urn:grafr:entity:src/api.rs#create_order',
          display_name: 'POST /orders',
          capability_label: 'Order Management',
          repo_path: 'src/api.rs',
          start_line: 14,
          constraint_component: 'SPARQLConstraintComponent',
          plain_message: 'POST /orders violates layer boundary into Infrastructure.',
          remediation_hint: 'Route persistence through the Orders repository interface.',
        },
      ],
      linked_test_count: 8,
      badges_by_iri: {},
    };

    const healthNb: NeighborhoodResponse = {
      ...createOrderNb,
      iri: 'urn:grafr:entity:src/api.rs#health_check',
      seed_entities: ['urn:grafr:entity:src/api.rs#health_check'],
      friendly_violations: [],
      linked_test_count: 0,
    };

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/m5-insp' }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(JSON.stringify(l3Nodes), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/neighborhood')) {
        if (url.includes('health_check')) {
          return new Response(JSON.stringify(healthNb), { status: 200 });
        }
        return new Response(JSON.stringify(createOrderNb), { status: 200 });
      }
      if (url.startsWith('/api/v1/entity/source')) {
        return new Response(
          JSON.stringify({
            iri: 'urn:grafr:entity:src/api.rs#create_order',
            repo_path: 'src/api.rs',
            language: 'rust',
            start_line: 14,
            end_line: 18,
            highlight_start_line: 14,
            highlight_end_line: 18,
            snippet: 'pub async fn create_order() {}',
            truncated: false,
          }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan/draft')) {
        return new Response(JSON.stringify({ has_draft: false, draft_quad_count: 0, plan: { active: false, all_satisfied: true, structural_satisfied: true, include_heuristic: false, total_operations: 0, satisfied_count: 0, unsatisfied_count: 0, operations: [] }, friendly_violations: [] }), { status: 200 });
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);
    const ep1 = await screen.findByTestId('c4-node-urn:grafr:entity:src/api.rs#create_order');
    await user.click(within(ep1).getByRole('button', { name: 'Details' }));

    const inspector = await screen.findByTestId('explorer-inspector');
    expect(await within(inspector).findByTestId('test-traceability-badge')).toHaveTextContent(
      'Verified by 8 tests',
    );
    const violSection = await within(inspector).findByTestId('friendly-violations-section');
    expect(violSection).toHaveTextContent('Order Management');
    expect(violSection).toHaveTextContent(
      'POST /orders violates layer boundary into Infrastructure.',
    );
    expect(violSection).toHaveTextContent(
      'Route persistence through the Orders repository interface.',
    );
    expect(violSection.textContent).not.toContain('urn:grafr:');

    // Clicking Code Peek inside the violation switches to the Code Peek tab
    await user.click(within(violSection).getByRole('button', { name: 'Code Peek' }));
    expect(await within(inspector).findByTestId('code-peek-snippet')).toHaveTextContent(
      'pub async fn create_order() {}',
    );

    // Inspecting endpoint with 0 linked tests shows "No linked tests"
    const ep2 = await screen.findByTestId('c4-node-urn:grafr:entity:src/api.rs#health_check');
    await user.click(within(ep2).getByRole('button', { name: 'Details' }));
    await user.click(within(inspector).getByRole('tab', { name: 'Overview' }));
    expect(await within(inspector).findByTestId('test-traceability-badge')).toHaveTextContent(
      'No linked tests',
    );
  });
});

function buildSampleStaticSnapshot(redacted: boolean): StaticPortalSnapshot {
  return {
    schema_version: '1',
    redacted,
    repo_name: 'acme-commerce',
    commit_sha: 'a1b2c3d',
    generated_at: '2026-12-29T04:00:00Z',
    executive_summary: {
      repo_name: 'acme-commerce',
      commit_sha: 'a1b2c3d',
      generated_at: '2026-12-29T04:00:00Z',
      language_breakdown: { rust: 4, typescript: 2, sql: 1 },
      total_capabilities: 3,
      total_modules: 4,
      total_entities: 6,
      total_endpoints: 2,
      total_datastores: 1,
      curation_coverage: { curated: 4, inferred: 1, unmapped: 1 },
      guardrail_count: 1,
      shacl_violation_count: 0,
      test_traceability: {
        endpoints_with_tests: 1,
        total_endpoints: 2,
        coverage_percentage: 50,
      },
      edge_confidence: {
        resolved_edges_in_slice: 8,
        heuristic_edges_in_slice: 0,
        resolved_percentage: 100,
      },
    },
    concepts: [
      {
        iri: 'urn:grafr:concept:checkout',
        pref_label: 'Web Checkout',
        definition: 'Storefront UI submitting customer orders.',
        curation_state: 'curated',
        summary: 'Storefront UI submitting customer orders.',
        summary_source: 'curated',
        member_module_count: 1,
        member_entity_count: 1,
        linked_test_count: 0,
        badges: ['curated'],
      },
      {
        iri: 'urn:grafr:concept:orders',
        pref_label: 'Order Management',
        definition: 'Accepts order API requests and persists orders.',
        curation_state: 'curated',
        summary: 'Accepts order API requests and persists orders.',
        summary_source: 'curated',
        member_module_count: 2,
        member_entity_count: 4,
        linked_test_count: 2,
        badges: ['curated'],
      },
      {
        iri: 'urn:grafr:concept:fulfillment',
        pref_label: 'Fulfillment',
        definition: 'Ships completed orders.',
        curation_state: 'inferred',
        summary: 'Ships completed orders.',
        summary_source: 'inferred',
        member_module_count: 1,
        member_entity_count: 1,
        linked_test_count: 0,
        badges: ['inferred'],
      },
    ],
    modules: [
      {
        iri: 'urn:grafr:entity:web/checkout.ts',
        repo_path: 'web/checkout.ts',
        display_name: 'Checkout',
        summary: 'Frontend checkout submission client.',
        summary_source: 'curated',
        language: 'typescript',
        member_entity_count: 1,
        roles: ['UiClient'],
        domain_concepts: ['urn:grafr:concept:checkout'],
        contract_keys: ['http:POST:/api/orders'],
        linked_test_count: 0,
        badges: ['curated'],
      },
      {
        iri: 'urn:grafr:entity:src/orders.rs',
        repo_path: 'src/orders.rs',
        display_name: 'Orders',
        summary: 'Handles order creation and persistence.',
        summary_source: 'curated',
        language: 'rust',
        member_entity_count: 2,
        roles: ['HttpHandler'],
        domain_concepts: ['urn:grafr:concept:orders'],
        contract_keys: ['http:POST:/api/orders', 'db:table:orders'],
        linked_test_count: 2,
        badges: ['curated'],
      },
      {
        iri: 'urn:grafr:entity:src/fulfillment.rs',
        repo_path: 'src/fulfillment.rs',
        display_name: 'Fulfillment',
        summary: 'Updates order shipment status.',
        summary_source: 'inferred',
        language: 'rust',
        member_entity_count: 1,
        roles: ['Service'],
        domain_concepts: ['urn:grafr:concept:fulfillment'],
        contract_keys: ['db:table:orders'],
        linked_test_count: 0,
        badges: ['inferred'],
      },
      {
        iri: 'urn:grafr:entity:db/schema.sql',
        repo_path: 'db/schema.sql',
        display_name: 'Schema',
        summary: 'SQL table definitions.',
        summary_source: 'synthesized',
        language: 'sql',
        member_entity_count: 1,
        roles: ['DataStore'],
        domain_concepts: ['urn:grafr:concept:orders'],
        contract_keys: ['db:table:orders'],
        linked_test_count: 0,
        badges: ['curated'],
      },
    ],
    entities: [
      {
        iri: 'urn:grafr:entity:web/checkout.ts#submitOrder',
        entity_kind: 'Callable',
        qualified_name: 'submitOrder',
        display_name: 'Submit Order',
        summary: 'Submits checkout cart to POST /api/orders.',
        summary_source: 'curated',
        enclosing_module: 'urn:grafr:entity:web/checkout.ts',
        repo_path: 'web/checkout.ts',
        language: 'typescript',
        visibility: 'pub',
        start_line: 1,
        end_line: 5,
        roles: ['UiClient'],
        domain_concepts: ['urn:grafr:concept:checkout'],
        contract_keys: ['http:POST:/api/orders'],
        linked_test_count: 0,
        badges: ['curated'],
      },
      {
        iri: 'urn:grafr:entity:src/orders.rs#create_order',
        entity_kind: 'Endpoint',
        qualified_name: 'create_order',
        display_name: 'POST /api/orders',
        summary: 'Creates and validates a new order.',
        summary_source: 'curated',
        enclosing_module: 'urn:grafr:entity:src/orders.rs',
        repo_path: 'src/orders.rs',
        language: 'rust',
        visibility: 'pub',
        signature: redacted ? undefined : 'pub async fn create_order(id: &str) -> bool',
        start_line: 3,
        end_line: 8,
        roles: ['HttpHandler'],
        domain_concepts: ['urn:grafr:concept:orders'],
        contract_keys: ['http:POST:/api/orders'],
        linked_test_count: 2,
        badges: ['curated'],
      },
      {
        iri: 'urn:grafr:entity:src/orders.rs#save_order',
        entity_kind: 'Callable',
        qualified_name: 'save_order',
        display_name: 'Save Order',
        summary: 'Inserts a row into the orders table.',
        summary_source: 'curated',
        enclosing_module: 'urn:grafr:entity:src/orders.rs',
        repo_path: 'src/orders.rs',
        language: 'rust',
        visibility: 'pub',
        start_line: 10,
        end_line: 14,
        roles: ['Repository'],
        domain_concepts: ['urn:grafr:concept:orders'],
        contract_keys: ['db:table:orders'],
        linked_test_count: 1,
        badges: ['curated'],
      },
      {
        iri: 'urn:grafr:entity:src/fulfillment.rs#ship_order',
        entity_kind: 'Callable',
        qualified_name: 'ship_order',
        display_name: 'Ship Order',
        summary: 'Marks order as shipped.',
        summary_source: 'inferred',
        enclosing_module: 'urn:grafr:entity:src/fulfillment.rs',
        repo_path: 'src/fulfillment.rs',
        language: 'rust',
        visibility: 'pub',
        start_line: 1,
        end_line: 5,
        roles: ['Service'],
        domain_concepts: ['urn:grafr:concept:fulfillment'],
        contract_keys: ['db:table:orders'],
        linked_test_count: 0,
        badges: ['inferred'],
      },
      {
        iri: 'urn:grafr:entity:db/schema.sql#orders',
        entity_kind: 'DataStore',
        qualified_name: 'orders',
        display_name: 'Orders Table',
        summary: 'Primary orders database table.',
        summary_source: 'synthesized',
        enclosing_module: 'urn:grafr:entity:db/schema.sql',
        repo_path: 'db/schema.sql',
        language: 'sql',
        visibility: 'pub',
        start_line: 1,
        end_line: 4,
        roles: ['DataStore'],
        domain_concepts: ['urn:grafr:concept:orders'],
        contract_keys: ['db:table:orders'],
        linked_test_count: 0,
        badges: ['curated'],
      },
    ],
    external_symbols: [
      {
        iri: 'urn:grafr:ext:cargo:stripe#charge',
        package_iri: 'urn:grafr:ext:cargo:stripe',
        ecosystem: 'cargo',
        package_name: 'stripe',
        qualified_name: 'charge',
        display_name: 'cargo:stripe#charge',
      },
    ],
    relations: [
      {
        source: 'urn:grafr:entity:src/orders.rs#create_order',
        target: 'urn:grafr:entity:src/orders.rs#save_order',
        kind: 'calls',
        confidence: 'resolved',
      },
      {
        source: 'urn:grafr:entity:src/orders.rs#save_order',
        target: 'urn:grafr:ext:cargo:stripe#charge',
        kind: 'dependsOn',
        confidence: 'resolved',
      },
    ],
    contracts: [
      {
        source: 'urn:grafr:entity:web/checkout.ts#submitOrder',
        target: 'urn:grafr:entity:src/orders.rs#create_order',
        predicates: ['callsEndpoint'],
        contract_keys: ['http:POST:/api/orders'],
      },
      {
        source: 'urn:grafr:entity:src/orders.rs#save_order',
        target: 'urn:grafr:entity:db/schema.sql#orders',
        predicates: ['writesTo'],
        contract_keys: ['db:table:orders'],
      },
      {
        source: 'urn:grafr:entity:src/fulfillment.rs#ship_order',
        target: 'urn:grafr:entity:db/schema.sql#orders',
        predicates: ['readsFrom', 'writesTo'],
        contract_keys: ['db:table:orders'],
      },
    ],
    data_access_matrix: [
      {
        data_store_iri: 'urn:grafr:entity:db/schema.sql#orders',
        data_store_name: 'orders',
        repo_path: 'db/schema.sql',
        contract_keys: ['db:table:orders'],
        readers: [
          {
            entity_iri: 'urn:grafr:entity:src/fulfillment.rs#ship_order',
            display_name: 'Ship Order',
            repo_path: 'src/fulfillment.rs',
            module_iri: 'urn:grafr:entity:src/fulfillment.rs',
            capability_iri: 'urn:grafr:concept:fulfillment',
            capability_label: 'Fulfillment',
            predicates: ['readsFrom', 'writesTo'],
          },
        ],
        writers: [
          {
            entity_iri: 'urn:grafr:entity:src/orders.rs#save_order',
            display_name: 'Save Order',
            repo_path: 'src/orders.rs',
            module_iri: 'urn:grafr:entity:src/orders.rs',
            capability_iri: 'urn:grafr:concept:orders',
            capability_label: 'Order Management',
            predicates: ['writesTo'],
          },
          {
            entity_iri: 'urn:grafr:entity:src/fulfillment.rs#ship_order',
            display_name: 'Ship Order',
            repo_path: 'src/fulfillment.rs',
            module_iri: 'urn:grafr:entity:src/fulfillment.rs',
            capability_iri: 'urn:grafr:concept:fulfillment',
            capability_label: 'Fulfillment',
            predicates: ['readsFrom', 'writesTo'],
          },
        ],
        reader_capabilities: ['Fulfillment'],
        writer_capabilities: ['Fulfillment', 'Order Management'],
        multi_writer: true,
      },
    ],
    vendor_footprint: [
      {
        package_key: 'cargo:stripe',
        ecosystem: 'cargo',
        package_name: 'stripe',
        capabilities: ['Order Management'],
        modules: ['src/orders.rs'],
        symbol_count: 1,
      },
    ],
    guardrails: [
      {
        shape_iri: 'urn:grafr:shape:NoCircularModulesShape',
        relative_file: '.grafr/shapes/architecture.shacl.ttl',
        title: 'No Circular Modules',
        description: 'Modules must not form circular dependencies.',
        target_classes: ['Module'],
        violation_count: 0,
      },
    ],
    source_snippets: redacted
      ? {}
      : {
          'urn:grafr:entity:src/orders.rs#create_order': {
            iri: 'urn:grafr:entity:src/orders.rs#create_order',
            repo_path: 'src/orders.rs',
            language: 'rust',
            start_line: 3,
            end_line: 8,
            highlight_start_line: 3,
            highlight_end_line: 8,
            snippet: 'pub async fn create_order(id: &str) -> bool { true }',
            truncated: false,
          },
        },
  };
}

describe('Static Portal Mode, Executive System Overview & Manager Recipes (Milestone M7)', () => {
  const originalWebSocket = globalThis.WebSocket;

  beforeEach(() => {
    FakeWebSocket.instances = [];
    globalThis.WebSocket = FakeWebSocket as unknown as typeof WebSocket;
    window.localStorage.clear();
    delete window.__GRAFR_STATIC_SNAPSHOT__;
    window.history.replaceState(null, '', '/');
  });

  afterEach(() => {
    delete window.__GRAFR_STATIC_SNAPSHOT__;
    vi.restoreAllMocks();
    window.localStorage.clear();
    globalThis.WebSocket = originalWebSocket;
  });

  it('boots Static Portal Mode with zero auth/WebSocket calls, hides daemon mutations, supports C4 drill-down, search, flow, impact, and redacted Code Peek', async () => {
    const user = userEvent.setup();
    window.__GRAFR_STATIC_SNAPSHOT__ = buildSampleStaticSnapshot(true);

    const fetchSpy = vi.spyOn(globalThis, 'fetch');

    render(<StudioApp />);

    // 1. Instant boot with zero auth/session fetch and zero WebSocket connections
    const snapshotPill = await screen.findByTestId('static-snapshot-pill');
    expect(snapshotPill).toHaveTextContent(
      'Read-Only Snapshot · Commit a1b2c3d · Generated 2026-12-29',
    );
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(FakeWebSocket.instances).toHaveLength(0);

    // 2. Daemon-only mutation controls are hidden in Static Portal Mode
    expect(screen.queryByRole('button', { name: /change requests/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /capability map/i })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /sign out/i })).not.toBeInTheDocument();
    expect(screen.queryByTestId('review-diff-toggle')).not.toBeInTheDocument();

    // Verify mutation guard throws read-only error if invoked programmatically
    await expect(studioApi.mutatePlan({ action: 'complete' })).rejects.toThrow(
      /Read-only static portal/i,
    );

    // 3. Executive System Overview auto-surfaces on Static Portal boot with full briefing metrics
    const overviewDrawer = await screen.findByTestId('executive-overview-drawer');
    expect(within(overviewDrawer).getByTestId('overview-languages')).toHaveTextContent('rust · 4');
    expect(within(overviewDrawer).getByTestId('overview-languages')).toHaveTextContent(
      'typescript · 2',
    );
    expect(within(overviewDrawer).getByTestId('overview-curation-meter')).toHaveTextContent(
      '67% Verified',
    );
    expect(within(overviewDrawer).getByTestId('overview-test-traceability')).toHaveTextContent(
      '1 / 2 endpoints verified (50%)',
    );
    expect(within(overviewDrawer).getByTestId('overview-edge-confidence')).toHaveTextContent(
      '100% Resolved',
    );

    // Clicking a Business Capability card jumps straight to Level 2 scoped to that capability!
    await user.click(
      within(overviewDrawer).getByTestId('overview-capability-urn:grafr:concept:orders'),
    );
    const ordersModNode = await screen.findByTestId('c4-node-urn:grafr:entity:src/orders.rs');
    expect(ordersModNode).toBeInTheDocument();

    // 4. Drill down Level 2 -> Level 3 & inspect Flow Trace, Blast Radius, and redacted Code Peek
    await user.click(within(ordersModNode).getByRole('button', { name: /explore inside/i }));
    const epNode = await screen.findByTestId(
      'c4-node-urn:grafr:entity:src/orders.rs#create_order',
    );
    await user.click(within(epNode).getByRole('button', { name: 'Details' }));

    const inspector = await screen.findByTestId('explorer-inspector');
    await user.click(within(inspector).getByRole('tab', { name: 'Flow Trace' }));
    expect(await within(inspector).findByText('Submit Order')).toBeInTheDocument();
    expect(await within(inspector).findByText('Save Order')).toBeInTheDocument();

    await user.click(within(inspector).getByRole('tab', { name: 'Blast Radius' }));
    expect(await within(inspector).findByText(/1 direct/i)).toBeInTheDocument();

    await user.click(within(inspector).getByRole('tab', { name: 'Code Peek' }));
    expect(await within(inspector).findByTestId('code-peek-snippet')).toHaveTextContent(
      'Source code hidden in Executive Privacy Mode',
    );

    // 5. Global Search works offline from the snapshot
    const searchInput = screen.getByTestId('global-search-input');
    await user.type(searchInput, 'Ship Order');
    const dropdown = await screen.findByTestId('global-search-results');
    expect(await within(dropdown).findByText('Ship Order')).toBeInTheDocument();
    await user.click(within(dropdown).getByRole('option', { name: /Ship Order/i }));
    expect(
      await screen.findByTestId('c4-node-urn:grafr:entity:src/fulfillment.rs#ship_order'),
    ).toBeInTheDocument();

    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it('runs all 3 Manager Recipes (Path Finder highlighting canvas, Vendor Footprint, Data Access Matrix) in Static Portal Mode', async () => {
    const user = userEvent.setup();
    window.__GRAFR_STATIC_SNAPSHOT__ = buildSampleStaticSnapshot(false);

    render(<StudioApp />);
    await screen.findByTestId('static-snapshot-pill');

    // Open Manager Recipes drawer
    await user.click(screen.getByTestId('manager-recipes-btn'));
    const recipesDrawer = await screen.findByTestId('manager-recipes-drawer');

    // Recipe 1: Path Finder ("Web Checkout" -> "orders" table) highlights canvas!
    const fromInput = within(recipesDrawer).getByTestId('path-from-input');
    await user.type(fromInput, 'Web Checkout');
    const fromSuggestions = within(recipesDrawer).getByTestId('path-from-suggestions');
    await user.click(
      await within(fromSuggestions).findByRole('button', { name: /Web Checkout/i }),
    );

    const toInput = within(recipesDrawer).getByTestId('path-to-input');
    await user.type(toInput, 'orders');
    const toSuggestions = within(recipesDrawer).getByTestId('path-to-suggestions');
    await user.click(
      await within(toSuggestions).findByRole('button', { name: /Orders Table|orders/i }),
    );

    await user.click(within(recipesDrawer).getByTestId('find-path-btn'));
    const pathResults = await within(recipesDrawer).findByTestId('path-finder-results');
    expect(pathResults).toHaveTextContent(/1 Path Found/i);
    expect(pathResults).toHaveTextContent(/calls API endpoint/i);
    expect(pathResults).toHaveTextContent(/writes to/i);

    // Canvas nodes in `highlight_iris` are highlighted (`data-sparql-highlighted="true"`)!
    await waitFor(() => {
      const checkoutCard = screen.getByTestId('c4-node-urn:grafr:concept:checkout');
      expect(checkoutCard).toHaveAttribute('data-sparql-highlighted', 'true');
    });

    // Recipe 2: Vendor Footprint filtering & detail expansion
    await user.click(within(recipesDrawer).getByTestId('recipe-tab-vendors'));
    const stripeBtn = await within(recipesDrawer).findByTestId('vendor-card-cargo:stripe');
    await user.click(stripeBtn);
    const stripeDetail = await within(recipesDrawer).findByTestId('vendor-detail-cargo:stripe');
    expect(stripeDetail).toHaveTextContent('Order Management');
    expect(stripeDetail).toHaveTextContent('src/orders.rs');

    // Recipe 3: Data Access Matrix showing explicit Writers, Readers & Multi-Writer badge
    await user.click(within(recipesDrawer).getByTestId('recipe-tab-data'));
    const ordersCard = await within(recipesDrawer).findByTestId('data-store-card-orders');
    expect(within(ordersCard).getByTestId('multi-writer-badge')).toHaveTextContent(
      'Multi-Writer Shared-Table Risk',
    );
    expect(ordersCard).toHaveTextContent('Save Order');
    expect(ordersCard).toHaveTextContent('Ship Order');
  });

  it('powers Executive System Overview and all 3 Manager Recipes in Live Explorer Mode via /api/v1/graph/overview and /api/v1/graph/paths', async () => {
    const user = userEvent.setup();
    const snap = buildSampleStaticSnapshot(false);
    const liveOverview: ExecutiveOverviewResponse = {
      executive_summary: snap.executive_summary,
      capabilities: snap.concepts,
      data_access_matrix: snap.data_access_matrix,
      vendor_footprint: snap.vendor_footprint,
      guardrails: snap.guardrails,
    };
    const livePaths: PathFinderResponse = {
      from_iri: 'urn:grafr:concept:checkout',
      to_iri: 'urn:grafr:entity:db/schema.sql#orders',
      max_depth: 6,
      found: true,
      paths: [
        {
          steps: [
            {
              source_iri: 'urn:grafr:entity:web/checkout.ts#submitOrder',
              source_label: 'Submit Order',
              target_iri: 'urn:grafr:entity:src/orders.rs#create_order',
              target_label: 'POST /api/orders',
              predicate: 'callsEndpoint',
              confidence: 'resolved',
              plain_explanation: 'Submit Order calls API endpoint POST /api/orders',
            },
          ],
          summary: 'Submit Order calls API endpoint POST /api/orders',
        },
      ],
      highlight_iris: ['urn:grafr:concept:checkout', 'urn:grafr:concept:orders'],
    };

    const requestedUrls: string[] = [];
    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      requestedUrls.push(url);

      if (url === '/api/v1/auth/session') {
        return new Response(
          JSON.stringify({ authenticated: true, worktree: '/tmp/live-recipes', port: 7878, pid: 1 }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/graph/hierarchy')) {
        return new Response(
          JSON.stringify({
            level: 1,
            lens: 'domain',
            include_heuristic: false,
            include_utilities: false,
            total_visible_items: 2,
            truncated: false,
            hidden_node_count: 0,
            hidden_edge_count: 0,
            filtered_utility_count: 0,
            nodes: [
              {
                id: 'urn:grafr:concept:checkout',
                kind: 'domain_concept',
                label: 'Web Checkout',
                display_name: 'Web Checkout',
                drilldown_parent: 'urn:grafr:concept:checkout',
                in_parent_scope: true,
                member_module_count: 1,
                member_entity_count: 1,
                badges: ['curated'],
              },
              {
                id: 'urn:grafr:concept:orders',
                kind: 'domain_concept',
                label: 'Order Management',
                display_name: 'Order Management',
                drilldown_parent: 'urn:grafr:concept:orders',
                in_parent_scope: true,
                member_module_count: 2,
                member_entity_count: 4,
                badges: ['curated'],
              },
            ],
            edges: [],
          } satisfies HierarchyResponse),
          { status: 200 },
        );
      }
      if (url === '/api/v1/graph/overview') {
        return new Response(JSON.stringify(liveOverview), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/paths')) {
        return new Response(JSON.stringify(livePaths), { status: 200 });
      }
      if (url.startsWith('/api/v1/graph/search')) {
        return new Response(
          JSON.stringify({
            query: 'q',
            scope: 'all',
            total_matches: 2,
            results: [
              {
                id: 'urn:grafr:concept:checkout',
                kind: 'domain_concept',
                display_name: 'Web Checkout',
                label: 'Web Checkout',
                navigation_level: 1,
                badges: ['curated'],
                match_reason: 'Exact name match',
              },
              {
                id: 'urn:grafr:entity:db/schema.sql#orders',
                kind: 'data_store',
                entity_kind: 'DataStore',
                display_name: 'Orders Table',
                label: 'orders',
                navigation_level: 3,
                badges: ['curated'],
                match_reason: 'Exact name match',
              },
            ],
          } satisfies GraphSearchResponse),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan/draft')) {
        return new Response(
          JSON.stringify({
            has_draft: false,
            draft_quad_count: 0,
            plan: {
              active: false,
              all_satisfied: true,
              structural_satisfied: true,
              include_heuristic: false,
              total_operations: 0,
              satisfied_count: 0,
              unsatisfied_count: 0,
              operations: [],
            },
            friendly_violations: [],
          }),
          { status: 200 },
        );
      }
      if (url.startsWith('/api/v1/plan')) {
        return new Response(JSON.stringify(emptyPlan()), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    });

    render(<StudioApp />);
    await screen.findByTestId('c4-node-urn:grafr:concept:checkout');

    // Open System Overview via top-bar button
    await user.click(screen.getByTestId('system-overview-btn'));
    const overviewDrawer = await screen.findByTestId('executive-overview-drawer');
    expect(overviewDrawer).toHaveTextContent('acme-commerce');
    expect(requestedUrls).toContain('/api/v1/graph/overview');

    // Switch to Manager Recipes and run Path Finder -> hits /api/v1/graph/paths & highlights canvas
    await user.click(screen.getByTestId('manager-recipes-btn'));
    const recipesDrawer = await screen.findByTestId('manager-recipes-drawer');

    await user.type(within(recipesDrawer).getByTestId('path-from-input'), 'Web Checkout');
    await user.click(
      await within(within(recipesDrawer).getByTestId('path-from-suggestions')).findByRole(
        'button',
        { name: /Web Checkout/i },
      ),
    );
    await user.type(within(recipesDrawer).getByTestId('path-to-input'), 'Orders');
    await user.click(
      await within(within(recipesDrawer).getByTestId('path-to-suggestions')).findByRole(
        'button',
        { name: /Orders Table/i },
      ),
    );
    await user.click(within(recipesDrawer).getByTestId('find-path-btn'));

    const pathResults = await within(recipesDrawer).findByTestId('path-finder-results');
    expect(pathResults).toHaveTextContent('Submit Order calls API endpoint POST /api/orders');
    expect(requestedUrls.some((u) => u.startsWith('/api/v1/graph/paths?'))).toBe(true);

    await waitFor(() => {
      expect(screen.getByTestId('c4-node-urn:grafr:concept:checkout')).toHaveAttribute(
        'data-sparql-highlighted',
        'true',
      );
      expect(screen.getByTestId('c4-node-urn:grafr:concept:orders')).toHaveAttribute(
        'data-sparql-highlighted',
        'true',
      );
    });

    // Vendor Footprint & Data Access Matrix work identically in Live Explorer Mode
    await user.click(within(recipesDrawer).getByTestId('recipe-tab-vendors'));
    expect(await within(recipesDrawer).findByTestId('vendor-card-cargo:stripe')).toBeInTheDocument();

    await user.click(within(recipesDrawer).getByTestId('recipe-tab-data'));
    const ordersCard = await within(recipesDrawer).findByTestId('data-store-card-orders');
    expect(within(ordersCard).getByTestId('multi-writer-badge')).toBeInTheDocument();
  });
});
