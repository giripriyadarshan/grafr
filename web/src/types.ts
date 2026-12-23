export type C4Level = 1 | 2 | 3;
export type HierarchyLens = 'domain' | 'role' | 'contract';
export type HealthBadge =
  | 'curated'
  | 'inferred'
  | 'pending_change'
  | 'drifted'
  | 'gate_failed';

export interface SessionStatusResponse {
  authenticated: boolean;
  worktree?: string;
  port?: number;
  pid?: number;
}

export type SummarySource = 'curated' | 'inferred' | 'docstring' | 'synthesized';
export type SearchScope = 'all' | 'concept' | 'module' | 'symbol';
export type FlowDirection = 'both' | 'upstream' | 'downstream';
export type RiskLevel = 'low' | 'medium' | 'high';

export interface HierarchyNode {
  id: string;
  kind: string;
  entity_kind?: string;
  label: string;
  display_name?: string;
  summary?: string;
  summary_source?: SummarySource;
  has_child_concepts?: boolean;
  broader_concepts?: string[];
  start_line?: number;
  end_line?: number;
  drilldown_parent?: string;
  in_parent_scope: boolean;
  repo_path?: string;
  language?: string;
  has_parse_error?: boolean;
  visibility?: string;
  signature?: string;
  interface_fingerprint?: string;
  curation_state?: string;
  member_module_count: number;
  member_entity_count: number;
  architectural_roles?: string[];
  domain_concepts?: string[];
  contract_keys?: string[];
  badges: HealthBadge[];
}

export interface HierarchyEdge {
  id: string;
  source: string;
  target: string;
  kind: string;
  confidence: string;
  weight: number;
  contract_keys?: string[];
}

export interface HierarchyResponse {
  level: C4Level;
  lens: HierarchyLens;
  parent?: string;
  focus?: string;
  include_heuristic: boolean;
  include_utilities: boolean;
  include_tests?: boolean;
  total_visible_items: number;
  truncated: boolean;
  hidden_node_count: number;
  hidden_edge_count: number;
  filtered_utility_count: number;
  filtered_test_count?: number;
  behavioral_failed?: boolean;
  unwrapped_root_id?: string;
  unwrapped_root_label?: string;
  nodes: HierarchyNode[];
  edges: HierarchyEdge[];
}

export interface ContextBindingSummary {
  binding_iri: string;
  concept_iri: string;
  concept_pref_label?: string;
  curation_state: string;
  drift_state: string;
  interface_fingerprint: string;
  attributed_to?: string;
  rationale?: string;
}

export interface NeighborhoodEntity {
  entity_iri: string;
  entity_kind: string;
  repo_path: string;
  qualified_name: string;
  language: string;
  visibility: string;
  signature: string;
  interface_fingerprint: string;
  doc_summary?: string;
  start_line?: number;
  end_line?: number;
  architectural_roles: string[];
  contract_keys: string[];
  semantic_bindings: ContextBindingSummary[];
  badges: HealthBadge[];
}

export interface ContextExternalSymbolSummary {
  symbol_iri: string;
  ecosystem: string;
  package_name: string;
  qualified_name?: string;
}

export interface ContextRelationSummary {
  source_iri: string;
  target_iri: string;
  relation_kind: string;
  resolution_confidence: string;
}

export interface ContextContractLink {
  source_iri: string;
  target_iri: string;
  shared_contract_keys: string[];
}

export interface AffectedCallerSummary {
  entity_iri: string;
  entity_kind: string;
  repo_path: string;
  qualified_name: string;
  signature: string;
  relation_kind: string;
  target_iri: string;
}

export interface DomainConceptDetail {
  concept_iri: string;
  pref_label: string;
  alt_labels: string[];
  definition?: string;
  broader_iris: string[];
  curation_state: string;
  bound_entity_count: number;
  bound_entities: string[];
}

export type PlanOperationKind =
  | 'require_entity'
  | 'require_relation'
  | 'forbid_relation'
  | 'intent_spec';

export interface ViolatingRelation {
  source_iri: string;
  relation_kind: string;
  target_iri: string;
}

export interface EvaluatedPlanOperation {
  operation_iri: string;
  kind: PlanOperationKind;
  satisfied: boolean;
  message: string;
  target_entity?: string;
  entity_kind?: string;
  repo_path?: string;
  qualified_name?: string;
  bound_concept?: string;
  required_roles?: string[];
  realized_by?: string;
  resolved_entity_iri?: string;
  matched_via?: string;
  relation_source?: string;
  resolved_source_iri?: string;
  relation_target?: string;
  resolved_target_iri?: string;
  relation_kind?: string;
  intent_prompt?: string;
  violating_relations?: ViolatingRelation[];
}

export interface ShaclViolation {
  focus_node: string;
  source_shape?: string | null;
  result_path?: string | null;
  value?: string | null;
  constraint_component: string;
  severity: string;
  message: string;
}

export interface NeighborhoodResponse {
  iri: string;
  resolved_target_kind: string;
  hops: number;
  include_heuristic: boolean;
  seed_entities: string[];
  entities: NeighborhoodEntity[];
  external_symbols: ContextExternalSymbolSummary[];
  relations: ContextRelationSummary[];
  contract_links: ContextContractLink[];
  inbound_callers: AffectedCallerSummary[];
  domain_concepts: DomainConceptDetail[];
  active_change_operations: EvaluatedPlanOperation[];
  shacl_violations: ShaclViolation[];
  badges_by_iri: Record<string, HealthBadge[]>;
}

export interface ArchitecturalInvariantSummary {
  shape_iri: string;
  relative_file: string;
  target_classes: string[];
  messages: string[];
}

export interface ReconciliationPlanReport {
  active: boolean;
  all_satisfied: boolean;
  include_heuristic: boolean;
  total_operations: number;
  satisfied_count: number;
  unsatisfied_count: number;
  unsatisfied_operations: EvaluatedPlanOperation[];
  satisfied_operations: EvaluatedPlanOperation[];
  intent_specs: EvaluatedPlanOperation[];
  affected_callers: AffectedCallerSummary[];
  domain_concepts: DomainConceptDetail[];
  architectural_invariants: ArchitecturalInvariantSummary[];
}

export type PlanMutateRequest =
  | {
      action: 'require_entity';
      entity_kind?: string;
      repo_path?: string;
      qualified_name?: string;
      bound_concept?: string;
      intent_prompt?: string;
    }
  | {
      action: 'require_relation';
      source: string;
      target: string;
      relation_kind?: string;
      intent_prompt?: string;
    }
  | {
      action: 'forbid_relation';
      source: string;
      target: string;
      relation_kind?: string;
      intent_prompt?: string;
    }
  | {
      action: 'intent_spec';
      target_entity?: string;
      bound_concept?: string;
      intent_prompt: string;
    }
  | {
      action: 'bind';
      operation_iri: string;
      realized_entity_iri: string;
    }
  | {
      action: 'remove';
      operation_iri: string;
    }
  | {
      action: 'complete';
      force?: boolean;
      include_heuristic?: boolean;
    };

export interface PlanMutateResponse {
  outcome: Record<string, unknown>;
  plan: ReconciliationPlanReport;
}

export interface SemanticEnrichRequest {
  dry_run: boolean;
  provider?: string;
  model?: string;
  endpoint?: string;
  module_prefix?: string;
  drifted_only?: boolean;
  unmapped_only?: boolean;
  include_tests?: boolean;
  batch_size?: number;
  async_job?: boolean;
}

export interface TokenUsageReport {
  input_tokens: number;
  output_tokens: number;
  total_tokens: number;
}

export interface EnrichReport {
  dry_run: boolean;
  provider: string;
  model: string;
  endpoint: string;
  cli_only?: boolean;
  credential_configured: boolean;
  entities_count: number;
  existing_concepts_count: number;
  batches_count?: number;
  unbound_entities_remaining?: number;
  skipped_test_entities?: number;
  dropped_invalid_bindings?: number;
  two_pass_taxonomy_used?: boolean;
  proposed_concepts_written: number;
  proposed_bindings_written: number;
  skipped_curated_concepts: number;
  skipped_curated_bindings: number;
  usage: TokenUsageReport;
  estimated_cost_usd: number;
}

export interface EnrichJobStatus {
  running: boolean;
  job_id?: string;
  provider?: string;
  model?: string;
  phase: string;
  current_batch: number;
  total_batches: number;
  entities_count: number;
  bindings_written_so_far: number;
  error?: string;
  report?: EnrichReport;
}

export type SemanticCurateRequest =
  | {
      action: 'promote';
      targets?: string[];
      all?: boolean;
    }
  | {
      action: 'reject';
      targets?: string[];
      all_inferred?: boolean;
      force?: boolean;
    }
  | {
      action: 'merge';
      source_concept_iri: string;
      target_concept_iri: string;
    };

export interface SemanticCurateResponse {
  action: 'promote' | 'reject' | 'merge';
  promoted_concepts?: string[];
  promoted_bindings?: string[];
  rejected_concepts?: string[];
  rejected_bindings?: string[];
  source_concept?: string;
  target_concept?: string;
  preserved_alt_labels?: string[];
  rewritten_bindings?: number;
}

export interface ShapeFileSummary {
  relative_path: string;
  node_shapes: string[];
  triple_count: number;
}

export interface BuiltinTemplateDescriptor {
  id: string;
  summary: string;
}

export interface ShapesListReport {
  files: ShapeFileSummary[];
  builtin_templates: BuiltinTemplateDescriptor[];
}

export interface InstallShapeTemplateRequest {
  template: string;
  from?: string;
  to?: string;
  to_external?: string;
  file?: string;
}

export interface InstalledShapeReport {
  shape_iri: string;
  file_path: string;
  total_triples: number;
}

export interface VerifyRunRequest {
  baseline?: string;
  allow_governance_edits?: boolean;
  include_heuristic?: boolean;
}

export interface GovernanceViolation {
  path: string;
  kind: string;
  message: string;
}

export interface GovernanceReport {
  passed: boolean;
  baseline: string;
  allow_governance_edits: boolean;
  authorized_realized_by_count: number;
  violations: GovernanceViolation[];
}

export interface SemanticGateReport {
  passed: boolean;
  skipped: boolean;
  shapes_files: string[];
  include_heuristic: boolean;
  filtered_heuristic_relations: number;
  change_plan_operations: number;
  unsatisfied_plan_operations: EvaluatedPlanOperation[];
  violations: ShaclViolation[];
}

export interface BehavioralCommandResult {
  phase: string;
  command: string;
  passed: boolean;
  exit_code?: number | null;
  stdout: string;
  stderr: string;
  duration_ms: number;
}

export interface BehavioralGateReport {
  passed: boolean;
  skipped: boolean;
  trusted: boolean;
  trust_status: string;
  configured_commands: number;
  results: BehavioralCommandResult[];
  error?: string | null;
}

export interface VerificationReport {
  passed: boolean;
  worktree: string;
  baseline: string;
  include_heuristic: boolean;
  governance: GovernanceReport;
  semantic_gate: SemanticGateReport;
  behavioral_gate: BehavioralGateReport;
}

export interface SparqlTermBinding {
  type: 'uri' | 'literal' | 'bnode' | 'triple';
  value: string | { subject: string; predicate: string; object: string };
  datatype?: string;
  'xml:lang'?: string;
}

export type SparqlResponse =
  | {
      kind: 'select';
      head: { vars: string[] };
      results: { bindings: Array<Record<string, SparqlTermBinding>> };
      matched_iris: string[];
    }
  | {
      kind: 'ask';
      head: Record<string, never>;
      boolean: boolean;
      matched_iris: string[];
    }
  | {
      kind: 'construct';
      triples: Array<{ subject: string; predicate: string; object: string }>;
      turtle: string;
      matched_iris: string[];
    }
  | {
      kind: 'update';
      applied: boolean;
      graphs: Record<string, number>;
      matched_iris: string[];
    };

export interface ControlPlaneEvent {
  event: string;
  sequence: number;
  payload: Record<string, unknown>;
}

export interface SearchResultItem {
  id: string;
  kind: string;
  entity_kind?: string;
  display_name: string;
  label: string;
  summary?: string;
  summary_source?: SummarySource;
  repo_path?: string;
  navigation_level: 1 | 2 | 3;
  parent_concept_iri?: string;
  parent_concept_label?: string;
  parent_module_iri?: string;
  parent_module_label?: string;
  badges: HealthBadge[];
  match_reason: string;
}

export interface GraphSearchResponse {
  query: string;
  scope: string;
  total_matches: number;
  results: SearchResultItem[];
}

export interface FlowStepSummary {
  node_id: string;
  display_name: string;
  kind: string;
  distance: number;
  summary?: string;
  repo_path?: string;
  via_verb?: string;
}

export interface FlowEdge extends HierarchyEdge {
  verb_label: string;
}

export interface FlowGraphResponse {
  focal_iri: string;
  focal_label: string;
  direction: FlowDirection;
  depth: number;
  include_heuristic: boolean;
  total_visible_items: number;
  truncated: boolean;
  hidden_node_count: number;
  hidden_edge_count: number;
  nodes: Array<HierarchyNode & { step_distance: number }>;
  edges: FlowEdge[];
  upstream_steps: FlowStepSummary[];
  downstream_steps: FlowStepSummary[];
}

export interface ImpactCapabilitySummary {
  concept_iri: string;
  label: string;
  definition?: string;
  affected_entity_count: number;
}

export interface ImpactEntityRef {
  entity_iri: string;
  display_name: string;
  entity_kind: string;
  repo_path: string;
  summary?: string;
  contract_keys: string[];
}

export interface ImpactModuleSummary {
  module_iri: string;
  repo_path: string;
  affected_entity_count: number;
}

export interface ImpactAnalysisResponse {
  target_iri: string;
  target_label: string;
  target_kind: string;
  risk_level: RiskLevel;
  risk_summary: string;
  direct_caller_count: number;
  transitive_caller_count: number;
  affected_capabilities: ImpactCapabilitySummary[];
  affected_endpoints: ImpactEntityRef[];
  affected_modules: ImpactModuleSummary[];
  direct_callers: ImpactEntityRef[];
  applicable_invariants: ArchitecturalInvariantSummary[];
}

export interface EntitySourceResponse {
  iri: string;
  repo_path: string;
  language: string;
  start_line: number;
  end_line: number;
  highlight_start_line: number;
  highlight_end_line: number;
  snippet: string;
  truncated: boolean;
}

export interface PlanBriefResponse {
  active: boolean;
  total_operations: number;
  satisfied_count: number;
  unsatisfied_count: number;
  scope_summary: string;
  affected_capabilities: string[];
  affected_modules: string[];
  agent_prompt: string;
  markdown_spec: string;
}
