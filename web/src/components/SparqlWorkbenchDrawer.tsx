import { useState } from 'react';
import type { SparqlResponse, SparqlTermBinding } from '../types';

const DEFAULT_SPARQL_QUERY = `PREFIX gr: <https://grafr.dev/ontology/core#>
PREFIX skos: <http://www.w3.org/2004/02/skos/core#>

SELECT ?concept ?label WHERE {
  GRAPH <urn:grafr:graph:vocabulary> {
    ?concept a skos:Concept ;
             skos:prefLabel ?label .
  }
}
ORDER BY ?concept`;

interface SparqlWorkbenchDrawerProps {
  highlightedCount: number;
  onExecute: (params: { query: string; confirm_update: boolean }) => Promise<SparqlResponse>;
  onClearHighlights: () => void;
  onClose: () => void;
}

function formatSparqlTerm(term?: SparqlTermBinding): string {
  if (!term) {
    return '';
  }
  if (typeof term.value === 'string') {
    return term.value;
  }
  return `${term.value.subject} ${term.value.predicate} ${term.value.object}`;
}

export function SparqlWorkbenchDrawer({
  highlightedCount,
  onExecute,
  onClearHighlights,
  onClose,
}: SparqlWorkbenchDrawerProps) {
  const [query, setQuery] = useState(DEFAULT_SPARQL_QUERY);
  const [confirmUpdate, setConfirmUpdate] = useState(false);
  const [result, setResult] = useState<SparqlResponse | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function handleRun() {
    if (!query.trim()) {
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const res = await onExecute({
        query,
        confirm_update: confirmUpdate,
      });
      setResult(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : 'SPARQL execution failed');
    } finally {
      setBusy(false);
    }
  }

  return (
    <aside className="studio-drawer" data-testid="sparql-workbench-drawer">
      <div className="drawer-header">
        <h2>SPARQL Highlight Workbench</h2>
        <button type="button" className="c4-btn-secondary" onClick={onClose}>
          Close
        </button>
      </div>

      {error && (
        <div className="drawer-error" role="alert">
          {error}
        </div>
      )}

      <div className="drawer-section">
        <label className="field-label">
          <span>SPARQL 1.1 Query or Confirmed Update</span>
          <textarea
            rows={9}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            style={{ fontFamily: 'ui-monospace, SFMono-Regular, Menlo, monospace' }}
          />
        </label>

        <label className="filter-toggle">
          <input
            type="checkbox"
            checked={confirmUpdate}
            onChange={(e) => setConfirmUpdate(e.target.checked)}
          />
          <span>Confirm SPARQL Update (vocabulary / semantic / desired only)</span>
        </label>

        <div className="button-bar">
          <button
            type="button"
            className="c4-btn-primary"
            disabled={busy || !query.trim()}
            onClick={() => void handleRun()}
          >
            Execute SPARQL
          </button>
          {highlightedCount > 0 && (
            <button
              type="button"
              className="c4-btn-secondary"
              onClick={onClearHighlights}
            >
              Clear Highlights ({highlightedCount})
            </button>
          )}
        </div>
      </div>

      {result && (
        <div className="drawer-section">
          <h3>
            Result ({result.kind.toUpperCase()}) · {result.matched_iris.length} matched IRIs
          </h3>

          {result.kind === 'select' && (
            <div style={{ overflowX: 'auto' }}>
              <table className="sparql-table">
                <thead>
                  <tr>
                    {result.head.vars.map((v) => (
                      <th key={v}>?{v}</th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {result.results.bindings.map((row, rIdx) => (
                    <tr key={rIdx}>
                      {result.head.vars.map((v) => (
                        <td key={v}>{formatSparqlTerm(row[v])}</td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}

          {result.kind === 'ask' && (
            <div className="status-ok">ASK Boolean: {result.boolean ? 'TRUE' : 'FALSE'}</div>
          )}

          {result.kind === 'construct' && (
            <pre className="turtle-pre">{result.turtle}</pre>
          )}

          {result.kind === 'update' && (
            <div className="status-ok">
              SPARQL Update applied across canonical write-through graphs.
            </div>
          )}
        </div>
      )}
    </aside>
  );
}
