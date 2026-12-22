import { useState } from 'react';
import type {
  EnrichJobStatus,
  EnrichReport,
  HierarchyNode,
  NeighborhoodResponse,
  SemanticCurateRequest,
  SemanticCurateResponse,
  SemanticEnrichRequest,
} from '../types';

interface SemanticCurationDrawerProps {
  visibleNodes: HierarchyNode[];
  neighborhood: NeighborhoodResponse | null;
  enrichProgress?: EnrichJobStatus | null;
  onEnrich: (req: SemanticEnrichRequest) => Promise<EnrichReport | null>;
  onCurate: (req: SemanticCurateRequest) => Promise<SemanticCurateResponse>;
  onClose: () => void;
}

const BUILTIN_CLI_PROVIDERS = new Set([
  'claude-cli',
  'codex-cli',
  'agy',
  'agy-cli',
  'opencode-cli',
]);

export function SemanticCurationDrawer({
  visibleNodes,
  neighborhood,
  enrichProgress = null,
  onEnrich,
  onCurate,
  onClose,
}: SemanticCurationDrawerProps) {
  const [modulePrefix, setModulePrefix] = useState('');
  const [driftedOnly, setDriftedOnly] = useState(false);
  const [unmappedOnly, setUnmappedOnly] = useState(false);
  const [includeTests, setIncludeTests] = useState(false);
  const [provider, setProvider] = useState('');
  const [model, setModel] = useState('');

  const [lastEnrich, setLastEnrich] = useState<EnrichReport | null>(null);
  const [lastCurateMessage, setLastCurateMessage] = useState<string | null>(null);

  const [sourceConceptIri, setSourceConceptIri] = useState('');
  const [targetConceptIri, setTargetConceptIri] = useState('');

  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const normalizedProvider = provider.trim().toLowerCase();
  const isTypedCustomCli = normalizedProvider === 'custom-cli';
  const isTypedBuiltinCli = BUILTIN_CLI_PROVIDERS.has(normalizedProvider);
  const isConfigCliOnly = normalizedProvider === '' && lastEnrich?.cli_only === true;
  const isCliOnlySelection = isTypedCustomCli || isTypedBuiltinCli || isConfigCliOnly;
  const cliProviderName = isTypedCustomCli
    ? 'custom-cli'
    : isTypedBuiltinCli
      ? normalizedProvider === 'agy-cli'
        ? 'agy'
        : normalizedProvider
      : (lastEnrich?.provider ?? '');

  async function runEnrichAction(dryRun: boolean) {
    setBusy(true);
    setError(null);
    try {
      const report = await onEnrich({
        dry_run: dryRun,
        module_prefix: modulePrefix.trim() || undefined,
        drifted_only: driftedOnly || undefined,
        unmapped_only: unmappedOnly || undefined,
        include_tests: includeTests || undefined,
        provider: provider.trim() || undefined,
        model: model.trim() || undefined,
      });
      if (report) {
        setLastEnrich(report);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Semantic enrichment failed');
    } finally {
      setBusy(false);
    }
  }

  async function runCurateAction(req: SemanticCurateRequest, summary: string) {
    setBusy(true);
    setError(null);
    try {
      await onCurate(req);
      setLastCurateMessage(summary);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Semantic curation failed');
    } finally {
      setBusy(false);
    }
  }

  const curatableItems: Array<{
    iri: string;
    label: string;
    state: 'inferred' | 'curated';
    drifted: boolean;
  }> = [];
  const seenIris = new Set<string>();

  for (const node of visibleNodes) {
    if (
      node.id.startsWith('urn:grafr:cluster:') ||
      node.id.startsWith('urn:grafr:plan:') ||
      node.id.startsWith('urn:grafr:ext:') ||
      node.kind === 'planned_entity' ||
      node.kind === 'planned_module'
    ) {
      continue;
    }
    const isInferred =
      node.curation_state === 'inferred' || node.badges.includes('inferred');
    const isCurated =
      node.curation_state === 'curated' || node.badges.includes('curated');
    if ((isInferred || isCurated) && !seenIris.has(node.id)) {
      seenIris.add(node.id);
      curatableItems.push({
        iri: node.id,
        label: node.label,
        state: isInferred ? 'inferred' : 'curated',
        drifted: node.badges.includes('drifted'),
      });
    }
  }

  if (neighborhood) {
    for (const ent of neighborhood.entities) {
      for (const b of ent.semantic_bindings) {
        if (!seenIris.has(ent.entity_iri)) {
          seenIris.add(ent.entity_iri);
          curatableItems.push({
            iri: ent.entity_iri,
            label: `${ent.qualified_name} → ${b.concept_pref_label ?? b.concept_iri}`,
            state: b.curation_state === 'curated' ? 'curated' : 'inferred',
            drifted: b.drift_state === 'drifted',
          });
        }
      }
    }
  }

  return (
    <aside className="studio-drawer" data-testid="semantic-curation-drawer">
      <div className="drawer-header">
        <h2>Semantic Enrichment &amp; Curation</h2>
        <button type="button" className="c4-btn-secondary" onClick={onClose}>
          Close
        </button>
      </div>

      {error && (
        <div className="drawer-error" role="alert">
          {error}
        </div>
      )}

      {lastCurateMessage && <div className="status-ok">{lastCurateMessage}</div>}

      <div className="drawer-section">
        <h3>Tier-3 Semantic Enrichment</h3>
        <label className="field-label">
          <span>Module Scope Prefix (optional)</span>
          <input
            type="text"
            value={modulePrefix}
            onChange={(e) => setModulePrefix(e.target.value)}
            placeholder="src/billing"
          />
        </label>
        <div className="bind-row">
          <label className="field-label" style={{ flex: 1 }}>
            <span>Provider Override</span>
            <input
              type="text"
              value={provider}
              onChange={(e) => setProvider(e.target.value)}
              placeholder="ollama / openai / anthropic / gemini"
            />
          </label>
          <label className="field-label" style={{ flex: 1 }}>
            <span>Model Override</span>
            <input
              type="text"
              value={model}
              onChange={(e) => setModel(e.target.value)}
              placeholder="default from config.toml"
            />
          </label>
        </div>
        <label className="filter-toggle">
          <input
            type="checkbox"
            checked={driftedOnly}
            onChange={(e) => {
              setDriftedOnly(e.target.checked);
              if (e.target.checked) {
                setUnmappedOnly(false);
              }
            }}
          />
          <span>Enrich drifted entities only</span>
        </label>
        <label className="filter-toggle">
          <input
            type="checkbox"
            checked={unmappedOnly}
            onChange={(e) => {
              setUnmappedOnly(e.target.checked);
              if (e.target.checked) {
                setDriftedOnly(false);
              }
            }}
          />
          <span>Enrich unmapped entities only</span>
        </label>
        <label className="filter-toggle">
          <input
            type="checkbox"
            checked={includeTests}
            onChange={(e) => setIncludeTests(e.target.checked)}
          />
          <span>Include test &amp; fixture files</span>
        </label>

        {isCliOnlySelection && (
          <div className="drawer-muted" data-testid="cli-only-enrichment-notice">
            {isTypedCustomCli ? (
              <>
                Custom CLI commands are CLI-only for security reasons. Run in your terminal:{' '}
                <code>grafr enrich --command &quot;&lt;cmd&gt;&quot;</code>
              </>
            ) : (
              <>
                CLI-agent provider (<code>{cliProviderName}</code>) is CLI-only for security
                reasons. Dry-run estimates are available here; run live enrichment in your
                terminal: <code>grafr enrich --provider {cliProviderName}</code>
              </>
            )}
          </div>
        )}

        <div className="button-bar">
          <button
            type="button"
            className="c4-btn-secondary"
            disabled={busy || isTypedCustomCli || Boolean(enrichProgress?.running)}
            onClick={() => void runEnrichAction(true)}
          >
            Estimate Tokens &amp; Cost
          </button>
          <button
            type="button"
            className="c4-btn-primary"
            disabled={busy || isCliOnlySelection || Boolean(enrichProgress?.running)}
            onClick={() => void runEnrichAction(false)}
          >
            {enrichProgress?.running ? 'Enrichment Running…' : 'Run Live Enrichment'}
          </button>
        </div>

        {enrichProgress && (enrichProgress.running || enrichProgress.phase === 'failed') && (
          <div
            className={enrichProgress.phase === 'failed' ? 'drawer-error' : 'op-card'}
            data-testid="enrich-progress-banner"
          >
            <div>
              <strong>
                {enrichProgress.phase === 'failed'
                  ? 'Background Enrichment Failed'
                  : enrichProgress.phase === 'taxonomy'
                    ? 'Pass 1/2: Inducing Global Capability Map…'
                    : enrichProgress.phase === 'classifying'
                      ? `Pass 2/2: Batch ${enrichProgress.current_batch} / ${enrichProgress.total_batches}`
                      : 'Starting Background Enrichment…'}
              </strong>
            </div>
            {enrichProgress.running && (
              <div className="drawer-muted">
                {enrichProgress.entities_count} entities queued ·{' '}
                {enrichProgress.bindings_written_so_far} bindings written so far
              </div>
            )}
            {enrichProgress.error && <div>{enrichProgress.error}</div>}
          </div>
        )}

        {lastEnrich && (
          <div className="op-card">
            <div>
              <strong>{lastEnrich.dry_run ? 'Dry-Run Estimate' : 'Live Enrichment Result'}</strong>{' '}
              ({lastEnrich.provider} / {lastEnrich.model})
            </div>
            <div>
              Entities: {lastEnrich.entities_count}
              {lastEnrich.batches_count && lastEnrich.batches_count > 1
                ? ` (${lastEnrich.batches_count} batches)`
                : ''}{' '}
              · Existing Concepts: {lastEnrich.existing_concepts_count}
              {lastEnrich.skipped_test_entities && lastEnrich.skipped_test_entities > 0
                ? ` · ${lastEnrich.skipped_test_entities} tests skipped`
                : ''}
            </div>
            <div>
              Tokens: <strong>{lastEnrich.usage.total_tokens}</strong> (
              {lastEnrich.usage.input_tokens} in / {lastEnrich.usage.output_tokens} out) · Est.
              Cost: <strong>${lastEnrich.estimated_cost_usd.toFixed(4)}</strong>
            </div>
            {!lastEnrich.dry_run && (
              <div className="status-ok">
                {lastEnrich.proposed_concepts_written} concepts,{' '}
                {lastEnrich.proposed_bindings_written} bindings written (Curated protected:{' '}
                {lastEnrich.skipped_curated_concepts} concepts,{' '}
                {lastEnrich.skipped_curated_bindings} bindings)
                {lastEnrich.dropped_invalid_bindings && lastEnrich.dropped_invalid_bindings > 0
                  ? ` · ${lastEnrich.dropped_invalid_bindings} invalid skipped`
                  : ''}
                {lastEnrich.unbound_entities_remaining && lastEnrich.unbound_entities_remaining > 0
                  ? ` · ${lastEnrich.unbound_entities_remaining} unbound remaining`
                  : ''}
              </div>
            )}
          </div>
        )}
      </div>

      <div className="drawer-section">
        <div className="op-card-header">
          <h3>Curation Queue ({curatableItems.length})</h3>
          <button
            type="button"
            className="c4-btn-secondary"
            disabled={busy}
            onClick={() =>
              void runCurateAction(
                { action: 'promote', all: true },
                'Promoted all Inferred concepts and bindings to Curated.',
              )
            }
          >
            Promote All Inferred
          </button>
        </div>

        {curatableItems.length === 0 ? (
          <div className="drawer-muted">No semantic bindings or concepts in current slice.</div>
        ) : (
          <ul className="op-list">
            {curatableItems.map((item) => (
              <li key={item.iri} className="op-card">
                <div className="op-card-header">
                  <strong>{item.label}</strong>
                  <span className={`c4-badge c4-badge-${item.state}`}>{item.state}</span>
                </div>
                <code className="muted-inline">{item.iri}</code>
                {item.state === 'inferred' && (
                  <div className="button-bar">
                    <button
                      type="button"
                      className="c4-btn-primary"
                      aria-label={`Promote ${item.iri}`}
                      disabled={busy}
                      onClick={() =>
                        void runCurateAction(
                          { action: 'promote', targets: [item.iri] },
                          `Promoted ${item.label} to Curated.`,
                        )
                      }
                    >
                      Promote
                    </button>
                    <button
                      type="button"
                      className="c4-btn-danger"
                      aria-label={`Reject ${item.iri}`}
                      disabled={busy}
                      onClick={() =>
                        void runCurateAction(
                          { action: 'reject', targets: [item.iri] },
                          `Rejected inferred proposal ${item.label}.`,
                        )
                      }
                    >
                      Reject
                    </button>
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
      </div>

      <div className="drawer-section">
        <h3>Merge Duplicate DomainConcepts</h3>
        <label className="field-label">
          <span>Source Concept IRI</span>
          <input
            type="text"
            value={sourceConceptIri}
            onChange={(e) => setSourceConceptIri(e.target.value)}
            placeholder="urn:grafr:concept:duplicate"
          />
        </label>
        <label className="field-label">
          <span>Target Concept IRI</span>
          <input
            type="text"
            value={targetConceptIri}
            onChange={(e) => setTargetConceptIri(e.target.value)}
            placeholder="urn:grafr:concept:canonical"
          />
        </label>
        <button
          type="button"
          className="c4-btn-primary"
          disabled={busy || !sourceConceptIri.trim() || !targetConceptIri.trim()}
          onClick={() =>
            void runCurateAction(
              {
                action: 'merge',
                source_concept_iri: sourceConceptIri.trim(),
                target_concept_iri: targetConceptIri.trim(),
              },
              `Merged ${sourceConceptIri.trim()} into ${targetConceptIri.trim()}.`,
            )
          }
        >
          Merge Concepts
        </button>
      </div>
    </aside>
  );
}
