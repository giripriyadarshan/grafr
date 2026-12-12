import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computeDeterministicC4Layout } from './layout';
import { StudioApp } from './StudioApp';
import type {
  EnrichReport,
  HealthBadge,
  HierarchyResponse,
  InstallShapeTemplateRequest,
  NeighborhoodResponse,
  PlanMutateRequest,
  ReconciliationPlanReport,
  SemanticCurateRequest,
  SemanticEnrichRequest,
  ShapesListReport,
  SparqlResponse,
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
    window.history.replaceState(null, '', '/');
  });

  afterEach(() => {
    vi.restoreAllMocks();
    globalThis.WebSocket = originalWebSocket;
  });

  it('bootstraps #token=... into an HttpOnly cookie session, scrubs window.location.hash, and connects WS /api/v1/events', async () => {
    window.history.replaceState(null, '', '/#token=secret-daemon-token-99');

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
    window.history.replaceState(null, '', '/');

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
    expect(FakeWebSocket.instances).toHaveLength(1);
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
});
