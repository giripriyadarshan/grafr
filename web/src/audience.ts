import type {
  DiffOverlayKind,
  FriendlyViolation,
  HealthBadge,
  HierarchyNode,
  PlanOperationKind,
  RiskLevel,
  ShaclViolation,
  SummarySource,
} from './types';

export type StudioMode = 'explorer' | 'architect';

const STUDIO_MODE_STORAGE_KEY = 'grafr_studio_mode';

function isStudioMode(value: string | null | undefined): value is StudioMode {
  return value === 'explorer' || value === 'architect';
}

export function resolveInitialStudioMode(): StudioMode {
  if (typeof window !== 'undefined') {
    const params = new URLSearchParams(window.location.search);
    const queryMode = params.get('mode')?.toLowerCase();
    if (isStudioMode(queryMode)) {
      return queryMode;
    }

    try {
      const stored = window.localStorage.getItem(STUDIO_MODE_STORAGE_KEY)?.toLowerCase();
      if (isStudioMode(stored)) {
        return stored;
      }
    } catch {
      // Ignore storage access errors in restricted environments.
    }
  }

  return 'explorer';
}

export function persistStudioMode(mode: StudioMode): void {
  if (typeof window === 'undefined') {
    return;
  }
  try {
    window.localStorage.setItem(STUDIO_MODE_STORAGE_KEY, mode);
  } catch {
    // Ignore storage access errors in restricted environments.
  }
}

const EXPLORER_KIND_LABELS: Record<string, string> = {
  domain_concept: 'Business Capability',
  module: 'Component',
  endpoint: 'API Endpoint',
  callable: 'Function',
  type_definition: 'Data Model',
  typedefinition: 'Data Model',
  data_store: 'Database',
  datastore: 'Database',
  external_package: 'External Service',
  externalpackage: 'External Service',
  external_symbol: 'External Dependency',
  externalsymbol: 'External Dependency',
  unmapped_cluster: 'Code Area',
  role_cluster: 'Layer',
  contract_boundary: 'Integration Boundary',
  planned_entity: 'Planned Item',
  planned_module: 'Planned Component',
};

export function friendlyKindLabel(kind: string, entityKind?: string): string {
  if (entityKind) {
    const normalized = entityKind.toLowerCase();
    const mapped = EXPLORER_KIND_LABELS[normalized];
    if (mapped) {
      return mapped;
    }
    const snake = entityKind
      .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
      .toLowerCase();
    if (EXPLORER_KIND_LABELS[snake]) {
      return EXPLORER_KIND_LABELS[snake];
    }
  }
  const normalizedKind = kind.toLowerCase();
  if (EXPLORER_KIND_LABELS[normalizedKind]) {
    return EXPLORER_KIND_LABELS[normalizedKind];
  }
  return kind
    .split('_')
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(' ');
}

const EXPLORER_BADGE_LABELS: Record<HealthBadge, string> = {
  curated: 'Verified',
  inferred: 'AI Draft',
  pending_change: 'Change Planned',
  drifted: 'Needs Review',
  gate_failed: 'Rule Violation',
};

export function friendlyBadgeLabel(badge: HealthBadge): string {
  return EXPLORER_BADGE_LABELS[badge] ?? badge;
}

const EXPLORER_BADGE_EXPLANATIONS: Record<HealthBadge, string> = {
  curated: 'Reviewed and confirmed by your team.',
  inferred: 'Drafted automatically by AI and waiting for human verification.',
  pending_change: 'Included in an active change request that is not yet complete.',
  drifted: 'The underlying code changed since this description was last verified.',
  gate_failed: 'Violates an active project guardrail or verification check.',
};

export function friendlyBadgeExplanation(badge: HealthBadge): string {
  return EXPLORER_BADGE_EXPLANATIONS[badge] ?? '';
}

const SUMMARY_SOURCE_LABELS: Record<SummarySource, string> = {
  curated: 'Verified',
  inferred: 'AI Summary',
  docstring: 'From Docs',
  synthesized: 'Auto Summary',
};

export function friendlySummarySourceLabel(source: SummarySource): string {
  return SUMMARY_SOURCE_LABELS[source] ?? source;
}

const EDGE_VERB_LABELS: Record<string, string> = {
  calls: 'calls',
  communicates_via: 'connects via API/DB',
  communicatesvia: 'connects via API/DB',
  depends_on: 'uses',
  dependson: 'uses',
  planned_require: 'planned connection',
  planned_forbid: 'remove connection',
};

export function friendlyEdgeVerb(kind: string): string {
  const normalized = kind.toLowerCase();
  return EDGE_VERB_LABELS[normalized] ?? kind.replace(/_/g, ' ');
}

const RISK_LABELS: Record<RiskLevel, string> = {
  low: 'Low Risk',
  medium: 'Medium Risk',
  high: 'High Risk',
};

export function friendlyRiskLabel(risk: RiskLevel): string {
  return RISK_LABELS[risk] ?? risk;
}

const PLAN_OP_LABELS: Record<PlanOperationKind, string> = {
  intent_spec: 'Behavior Change',
  require_entity: 'New Item',
  require_relation: 'Connect Areas',
  forbid_relation: 'Decouple Areas',
  scope_fence: 'Scope Boundary',
  require_contract: 'Required Contract',
  forbid_entity: 'Remove Item',
  freeze_interface: 'Frozen Interface',
  acceptance_criterion: 'Acceptance Criterion',
  require_test: 'Test Requirement',
};

export function friendlyPlanOpLabel(kind: PlanOperationKind): string {
  return PLAN_OP_LABELS[kind] ?? kind;
}

const DIFF_STATUS_LABELS: Record<DiffOverlayKind, string> = {
  added: '+ Added',
  interface_changed: '~ Interface Changed',
  removed: '- Removed',
  out_of_scope: '! Out of Scope',
};

export function friendlyDiffLabel(status: DiffOverlayKind): string {
  return DIFF_STATUS_LABELS[status];
}

export function formatTestTraceabilityLabel(count?: number): string {
  if (!count || count <= 0) {
    return 'No linked tests';
  }
  return `Verified by ${count} ${count === 1 ? 'test' : 'tests'}`;
}

export function sanitizeGrafrText(raw: string): string {
  return raw.replace(/urn:grafr:[a-z]+:([^\s'"<>),;]+)/g, (full) => friendlyEndpointLabel(full));
}

export function formatViolationFallback(v: ShaclViolation): FriendlyViolation {
  const displayName = friendlyEndpointLabel(v.focus_node);
  const rawWithoutScheme = v.focus_node.replace(/^urn:grafr:entity:/, '');
  const repoPath = v.focus_node.startsWith('urn:grafr:entity:')
    ? rawWithoutScheme.split('#')[0] || null
    : null;
  const plainMessage = sanitizeGrafrText(v.message);
  let remediationHint = `Review ${displayName} and update the code or guardrail rule.`;
  if (v.message.toLowerCase().includes('circular')) {
    remediationHint = `Break the dependency cycle involving ${displayName} by extracting shared code or reversing one link.`;
  } else if (v.message.toLowerCase().includes('forbidden dependency')) {
    remediationHint = `Remove the forbidden dependency from ${repoPath ?? displayName} or route through an allowed interface.`;
  } else if (
    v.message.toLowerCase().includes('curated') ||
    v.message.toLowerCase().includes('boundconcept')
  ) {
    remediationHint = `Open Capability Map and link ${displayName} to a verified Business Capability.`;
  }
  return {
    focus_node: v.focus_node,
    display_name: displayName,
    capability_label: null,
    repo_path: repoPath,
    start_line: null,
    constraint_component: v.constraint_component,
    plain_message: plainMessage,
    remediation_hint: remediationHint,
  };
}

export function displayNodeName(
  node: Pick<HierarchyNode, 'display_name' | 'label'>,
): string {
  return node.display_name ?? node.label;
}

export function friendlyEndpointLabel(rawId: string): string {
  const withoutScheme = rawId
    .replace(/^urn:grafr:entity:/, '')
    .replace(/^urn:grafr:concept:/, '')
    .replace(/^urn:grafr:cluster:/, '')
    .replace(/^urn:grafr:plan:/, '')
    .replace(/^urn:grafr:ext:/, '');
  const hashIdx = withoutScheme.lastIndexOf('#');
  if (hashIdx >= 0 && hashIdx < withoutScheme.length - 1) {
    return withoutScheme.slice(hashIdx + 1);
  }
  return withoutScheme;
}

export function isConcreteLocalEntity(node: HierarchyNode): boolean {
  const nonLocalKinds = new Set([
    'domain_concept',
    'unmapped_cluster',
    'role_cluster',
    'contract_boundary',
    'external_package',
    'external_symbol',
    'planned_entity',
    'planned_module',
  ]);
  if (nonLocalKinds.has(node.kind)) {
    return false;
  }
  if (
    node.id.startsWith('urn:grafr:cluster:') ||
    node.id.startsWith('urn:grafr:concept:') ||
    node.id.startsWith('urn:grafr:plan:') ||
    node.id.startsWith('urn:grafr:ext:')
  ) {
    return false;
  }
  return true;
}

export function isImpactEligibleNode(node: HierarchyNode): boolean {
  if (
    node.kind === 'unmapped_cluster' ||
    node.kind === 'role_cluster' ||
    node.kind === 'contract_boundary' ||
    node.kind === 'planned_entity' ||
    node.kind === 'planned_module'
  ) {
    return false;
  }
  return (
    !node.id.startsWith('urn:grafr:cluster:') &&
    !node.id.startsWith('urn:grafr:plan:') &&
    !node.id.startsWith('urn:grafr:ext:')
  );
}
