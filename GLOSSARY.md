# Grafr

Grafr models a software repository's structure, domain meaning, architectural rules, and planned structural changes so humans and coding agents share a verifiable architectural source of truth.

## Code & Structure

**Code Entity**:
A named structural unit defined within the repository, such as a module, type definition, callable, endpoint, or data store.
_Avoid_: Node, AST node, resource

**External Symbol**:
A stub representing a third-party package, type, or callable referenced by the repository without indexing external dependency source code.
_Avoid_: Third-party node, vendor entity

**Structural Relation**:
A directed dependency between code entities or external symbols, such as containment, invocation, inheritance, or module dependency.
_Avoid_: Link, syntax edge

**Test Traceability**:
A deterministic structural link (`gr:verifies`) connecting a test entity (`gr:isTestEntity true`) to the production code entities it exercises, surfaced in verification evidence and Studio views.
_Avoid_: Coverage percentage, test tag

**Resolution Confidence**:
The certainty of a structural relation, classified as either statically **Resolved** across module scopes or **Heuristic** when inferred from unbound symbol names.
_Avoid_: Edge weight, probability score

**Contract Link**:
A cross-boundary dependency connecting code entities across languages or runtimes through a shared route template, schema name, RPC identifier, or table name.
_Avoid_: Remote call, cross-language import

**Architectural Role**:
A deterministic classification of a code entity's responsibility in the system—such as HTTP handler, repository, or event publisher—derived from its structural relations and external symbols.
_Avoid_: Stereotype, tag, tier-2 class

**Interface Fingerprint**:
A deterministic digest of a code entity's public contract—its qualified signature and resolved outbound structural relations—excluding internal implementation bodies.
_Avoid_: AST hash, file checksum

## Domain Knowledge & Curation

**Ontology**:
The closed, human-governed metamodel defining the valid kinds of code entities, architectural roles, and relationships across the system.
_Avoid_: Domain vocabulary, taxonomy, induced schema

**Domain Concept**:
A project-specific business capability, workflow, or subject-matter term organized in a hierarchical concept vocabulary.
_Avoid_: Domain class, OWL subclass, feature tag

**Semantic Binding**:
An explicit assertion linking a code entity to a domain concept it implements, together with provenance and the entity's interface fingerprint at the time of binding.
_Avoid_: Annotation, semantic edge, code comment

**Curation State**:
The authority level of a domain concept or semantic binding—either **Inferred** (proposed by a model or agent and open to revision) or **Curated** (ratified by a human and protected from automatic overwrite).
_Avoid_: Confidence score, approval flag

**Semantic Drift**:
The condition where a code entity's current interface fingerprint no longer matches the fingerprint recorded on its semantic binding.
_Avoid_: Stale file, broken link, syntax drift

## Planning, Governance & Verification

**Architectural Invariant**:
A standing structural or domain rule that the repository must satisfy at all times.
_Avoid_: Desired state, lint warning, guideline

**Change Plan**:
An ephemeral set of targeted structural and intent specifications describing a pending architectural modification, cleared once verified.
_Avoid_: Target snapshot, desired graph snapshot

**Change Operation**:
A typed instruction within a change plan—requiring an entity, requiring a relation, forbidding a relation, or attaching an intent spec—optionally binding a proposed placeholder to its realized code entity.
_Avoid_: Graph diff, triple delta

**Intent Spec**:
A natural-language behavioral and acceptance requirement attached to a proposed or modified entity within a change plan.
_Avoid_: Node comment, prompt card

**Governance Artifact**:
A protected repository specification—the ontology, architectural invariants, change plan, or verification configuration—that coding agents may not modify during implementation without explicit human authorization.
_Avoid_: Protected config, read-only file

**Reconciliation**:
The workflow in which an external coding agent inspects an active change plan and architectural invariants, modifies repository source code, and iterates until verification succeeds.
_Avoid_: Auto-patching, code generation

**Semantic Gate**:
The verification check confirming that every operation in the active change plan is satisfied and zero architectural invariants are violated.
_Avoid_: Structural diff, schema check

**Behavioral Gate**:
The verification check confirming that all configured repository typecheck, lint, and test suites pass against the current working tree.
_Avoid_: Test runner, CI build

**Scope Fence**:
A declarative edit boundary (`gr:ScopeFence`) in a change plan specifying allowed and precedence-winning frozen repository path prefixes enforced fail-closed during Stage 1 governance verification.
_Avoid_: File lock, gitignore, allowlist

**Plan Draft**:
An isolated, W3C PROV-O attributed candidate change plan staged in `.grafr/plan-draft.trig` by an external MCP agent for pre-flight SHACL simulation and human approval before promotion to `.grafr/desired.trig`.
_Avoid_: Uncommitted plan, scratch spec

**Verification Receipt**:
A deterministic JSON audit artifact emitted by `grafr verify --receipt` capturing commit SHA, governance artifact hashes, plan convergence, scope fence verdict, SHACL summary, edge confidence, and behavioral gate results.
_Avoid_: Test log, CI badge

**Manager Portal**:
A zero-server static read-only Explorer bundle exported via `grafr export html` (including `--single-file` and `--redact-source` modes) for offline stakeholder architecture review.
_Avoid_: Live dashboard, web server
