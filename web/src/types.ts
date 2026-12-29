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
export type VerificationMode = 'fast' | 'affected' | 'full';
export type DiffOverlayKind = 'added' | 'interface_changed' | 'removed' | 'out_of_scope';

export interface FriendlyViolation {
  focus_node: string;
  display_name: string;
  capability_label?: string | null;
  repo_path?: string | null;
  start_line?: number | null;
  constraint_component: string;
  plain_message: string;
  remediation_hint: string;
}

export interface TestEvidenceSummary {
  verified_with_test: number;
  verified_with_contract: number;
  advisory_no_evidence: number;
  require_test_total: number;
  require_test_satisfied: number;
}

export interface EdgeConfidenceSummary {
  resolved_edges_in_slice: number;
  heuristic_edges_in_slice: number;
  resolved_percentage: number;
}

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
  linked_test_count?: number;
  diff_status?: DiffOverlayKind;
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
  linked_test_count?: number;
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
  | 'intent_spec'
  | 'scope_fence'
  | 'require_contract'
  | 'forbid_entity'
  | 'freeze_interface'
  | 'acceptance_criterion'
  | 'require_test';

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
  allowed_prefixes?: string[];
  frozen_prefixes?: string[];
  required_contract_key?: string;
  contract_polarity?: string;
  expected_fingerprint?: string;
  observed_fingerprint?: string;
  required_test_target?: string;
  required_test_command?: string;
  linked_intent?: string;
  intent_verification_quality?: string;
  verifying_test_iris?: string[];
  require_semantic_binding?: boolean;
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
  friendly_violations?: FriendlyViolation[];
  linked_test_count?: number;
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
  friendly_violations?: FriendlyViolation[];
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
  mode?: VerificationMode;
  ci?: boolean;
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
  mode?: VerificationMode;
  scope_fence_passed?: boolean;
  test_evidence_summary?: TestEvidenceSummary;
  edge_confidence_summary?: EdgeConfidenceSummary;
  governance: GovernanceReport;
  semantic_gate: SemanticGateReport;
  behavioral_gate: BehavioralGateReport;
  friendly_violations?: FriendlyViolation[];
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

export interface DiffEntitySummary {
  entity_iri: string;
  entity_kind: string;
  repo_path: string;
  qualified_name: string;
  visibility: string;
  interface_fingerprint?: string;
}

export interface InterfaceChangedEntitySummary {
  entity_iri: string;
  entity_kind: string;
  repo_path: string;
  qualified_name: string;
  old_fingerprint: string;
  new_fingerprint: string;
}

export interface DiffEdgeSummary {
  source_iri: string;
  target_iri: string;
  relation_kind: string;
  resolution_confidence: string;
  contract_keys?: string[];
}

export interface DriftedBindingSummary {
  binding_iri: string;
  subject_entity_iri: string;
  concept_iri: string;
  curation_state: string;
  previous_drift_state: string;
  current_drift_state: string;
}

export interface ArchitectureDiffSummary {
  added_entity_count: number;
  removed_entity_count: number;
  interface_changed_count: number;
  added_edge_count: number;
  removed_edge_count: number;
  out_of_scope_count: number;
  undocumented_public_count: number;
  newly_drifted_binding_count: number;
  affected_capability_count: number;
}

export interface ArchitectureDiffReport {
  baseline: string;
  include_heuristic: boolean;
  has_head_commit: boolean;
  added_entities: DiffEntitySummary[];
  removed_entities: DiffEntitySummary[];
  interface_changed_entities: InterfaceChangedEntitySummary[];
  added_edges: DiffEdgeSummary[];
  removed_edges: DiffEdgeSummary[];
  out_of_scope_paths: string[];
  undocumented_public_entities: DiffEntitySummary[];
  newly_drifted_bindings: DriftedBindingSummary[];
  affected_capabilities: string[];
  summary: ArchitectureDiffSummary;
}

export interface PlanSimulationReport {
  predicted_passed: boolean;
  new_violations: ShaclViolation[];
  preexisting_violation_count: number;
  risk_level: RiskLevel;
  affected_capabilities: string[];
  affected_endpoints: string[];
  breaking_contract_warnings: string[];
  edge_confidence_summary: EdgeConfidenceSummary;
  friendly_violations?: FriendlyViolation[];
}

export interface PlanStatusReport {
  active: boolean;
  all_satisfied: boolean;
  structural_satisfied: boolean;
  include_heuristic: boolean;
  total_operations: number;
  satisfied_count: number;
  unsatisfied_count: number;
  operations: EvaluatedPlanOperation[];
}

export interface PlanDraftStatusResponse {
  has_draft: boolean;
  agent_id?: string | null;
  draft_quad_count: number;
  plan: PlanStatusReport;
  simulation?: PlanSimulationReport | null;
  friendly_violations?: FriendlyViolation[];
}

export interface ApprovePlanDraftResponse {
  approved: boolean;
  plan: ReconciliationPlanReport;
  friendly_violations?: FriendlyViolation[];
}

export interface DiscardPlanDraftResponse {
  discarded: boolean;
}

export interface CurationCoverageSummary {
  curated: number;
  inferred: number;
  unmapped: number;
}

export interface TestTraceabilitySummary {
  endpoints_with_tests: number;
  total_endpoints: number;
  coverage_percentage: number;
}

export interface ExecutiveSummary {
  repo_name: string;
  commit_sha: string;
  generated_at: string;
  language_breakdown: Record<string, number>;
  total_capabilities: number;
  total_modules: number;
  total_entities: number;
  total_endpoints: number;
  total_datastores: number;
  curation_coverage: CurationCoverageSummary;
  guardrail_count: number;
  shacl_violation_count: number;
  test_traceability: TestTraceabilitySummary;
  edge_confidence: EdgeConfidenceSummary;
}

export interface PortalConcept {
  iri: string;
  pref_label: string;
  alt_labels?: string[];
  definition?: string;
  broader_iris?: string[];
  curation_state: string;
  summary?: string;
  summary_source?: SummarySource;
  member_module_count: number;
  member_entity_count: number;
  linked_test_count: number;
  badges: HealthBadge[];
}

export interface PortalModule {
  iri: string;
  repo_path: string;
  display_name: string;
  summary?: string;
  summary_source?: SummarySource;
  language: string;
  member_entity_count: number;
  roles: string[];
  domain_concepts: string[];
  contract_keys: string[];
  linked_test_count: number;
  badges: HealthBadge[];
}

export interface PortalEntity {
  iri: string;
  entity_kind: string;
  qualified_name: string;
  display_name: string;
  summary?: string;
  summary_source?: SummarySource;
  enclosing_module?: string;
  repo_path: string;
  language: string;
  visibility: string;
  signature?: string;
  start_line?: number;
  end_line?: number;
  roles: string[];
  domain_concepts: string[];
  contract_keys: string[];
  linked_test_count: number;
  badges: HealthBadge[];
}

export interface PortalExternalSymbol {
  iri: string;
  package_iri: string;
  ecosystem: string;
  package_name: string;
  qualified_name?: string;
  display_name: string;
}

export interface PortalStructuralRelation {
  source: string;
  target: string;
  kind: string;
  confidence: string;
}

export interface PortalContractLink {
  source: string;
  target: string;
  predicates: string[];
  contract_keys: string[];
}

export interface PortalDataAccessAccessor {
  entity_iri: string;
  display_name: string;
  repo_path: string;
  module_iri?: string;
  capability_iri?: string;
  capability_label: string;
  predicates: string[];
}

export interface PortalDataAccessEntry {
  data_store_iri: string;
  data_store_name: string;
  repo_path: string;
  contract_keys: string[];
  readers: PortalDataAccessAccessor[];
  writers: PortalDataAccessAccessor[];
  reader_capabilities: string[];
  writer_capabilities: string[];
  multi_writer: boolean;
}

export interface PortalVendorEntry {
  package_key: string;
  ecosystem: string;
  package_name: string;
  capabilities: string[];
  modules: string[];
  symbol_count: number;
}

export interface PortalGuardrail {
  shape_iri: string;
  relative_file: string;
  title: string;
  description: string;
  target_classes: string[];
  violation_count: number;
}

export interface StaticPortalSnapshot {
  schema_version: string;
  redacted: boolean;
  repo_name: string;
  commit_sha: string;
  generated_at: string;
  executive_summary: ExecutiveSummary;
  concepts: PortalConcept[];
  modules: PortalModule[];
  entities: PortalEntity[];
  external_symbols: PortalExternalSymbol[];
  relations: PortalStructuralRelation[];
  contracts: PortalContractLink[];
  data_access_matrix: PortalDataAccessEntry[];
  vendor_footprint: PortalVendorEntry[];
  guardrails: PortalGuardrail[];
  active_plan_brief?: PlanBriefResponse;
  source_snippets: Record<string, EntitySourceResponse>;
}

export interface PathStep {
  source_iri: string;
  source_label: string;
  target_iri: string;
  target_label: string;
  predicate: string;
  confidence: string;
  plain_explanation: string;
}

export interface GraphPath {
  steps: PathStep[];
  summary: string;
}

export interface PathFinderResponse {
  from_iri: string;
  to_iri: string;
  max_depth: number;
  found: boolean;
  paths: GraphPath[];
  highlight_iris: string[];
}

export interface ExecutiveOverviewResponse {
  executive_summary: ExecutiveSummary;
  capabilities: PortalConcept[];
  data_access_matrix: PortalDataAccessEntry[];
  vendor_footprint: PortalVendorEntry[];
  guardrails: PortalGuardrail[];
}

declare global {
  interface Window {
    __GRAFR_STATIC_SNAPSHOT__?: StaticPortalSnapshot;
  }
}
