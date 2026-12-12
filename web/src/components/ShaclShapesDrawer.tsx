import { useState } from 'react';
import type {
  InstallShapeTemplateRequest,
  ShapesListReport,
  VerificationReport,
} from '../types';

interface ShaclShapesDrawerProps {
  shapes: ShapesListReport | null;
  lastVerification: VerificationReport | null;
  onInstallTemplate: (req: InstallShapeTemplateRequest) => Promise<void>;
  onRunVerify: (allowGovernanceEdits: boolean) => Promise<void>;
  onClose: () => void;
}

export function ShaclShapesDrawer({
  shapes,
  lastVerification,
  onInstallTemplate,
  onRunVerify,
  onClose,
}: ShaclShapesDrawerProps) {
  const [fromPrefix, setFromPrefix] = useState('');
  const [targetKind, setTargetKind] = useState<'module' | 'external'>('module');
  const [targetValue, setTargetValue] = useState('');
  const [allowGovEdits, setAllowGovEdits] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function runAction(fn: () => Promise<void>) {
    setBusy(true);
    setError(null);
    try {
      await fn();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'SHACL / Verification request failed');
    } finally {
      setBusy(false);
    }
  }

  return (
    <aside className="studio-drawer" data-testid="shacl-shapes-drawer">
      <div className="drawer-header">
        <h2>SHACL Architectural Invariants</h2>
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
        <h3>Active .grafr/shapes/*.ttl Files ({shapes?.files.length ?? 0})</h3>
        {!shapes || shapes.files.length === 0 ? (
          <div className="drawer-muted">
            No standing SHACL invariants installed yet. Enable a one-click template below.
          </div>
        ) : (
          <ul className="op-list">
            {shapes.files.map((f) => (
              <li key={f.relative_path} className="op-card">
                <div>
                  <strong>{f.relative_path}</strong> ({f.triple_count} triples)
                </div>
                {f.node_shapes.map((s) => (
                  <code key={s} className="muted-inline">
                    {s}
                  </code>
                ))}
              </li>
            ))}
          </ul>
        )}
      </div>

      <div className="drawer-section">
        <h3>One-Click Built-In SHACL Templates</h3>

        <div className="op-card">
          <div>
            <strong>no-circular-modules</strong>
          </div>
          <div className="drawer-muted">
            Forbid circular module dependencies across Resolved Structural Relations.
          </div>
          <button
            type="button"
            className="c4-btn-primary"
            aria-label="Enable no-circular-modules"
            disabled={busy}
            onClick={() =>
              void runAction(() => onInstallTemplate({ template: 'no-circular-modules' }))
            }
          >
            Enable Template
          </button>
        </div>

        <div className="op-card">
          <div>
            <strong>require-endpoint-concept</strong>
          </div>
          <div className="drawer-muted">
            Require every public Endpoint to carry a Curated DomainConcept Semantic Binding.
          </div>
          <button
            type="button"
            className="c4-btn-primary"
            aria-label="Enable require-endpoint-concept"
            disabled={busy}
            onClick={() =>
              void runAction(() => onInstallTemplate({ template: 'require-endpoint-concept' }))
            }
          >
            Enable Template
          </button>
        </div>

        <div className="op-card">
          <div>
            <strong>forbid-dependency</strong>
          </div>
          <div className="drawer-muted">
            Forbid dependencies from Layer/Module prefix A to Layer/Module B or External Package X.
          </div>
          <label className="field-label">
            <span>Forbid From Prefix</span>
            <input
              type="text"
              value={fromPrefix}
              onChange={(e) => setFromPrefix(e.target.value)}
              placeholder="src/api"
            />
          </label>
          <label className="field-label">
            <span>Forbidden Target Kind</span>
            <select
              value={targetKind}
              onChange={(e) => setTargetKind(e.target.value as 'module' | 'external')}
            >
              <option value="module">In-Repo Layer / Module Prefix</option>
              <option value="external">External Symbol Package</option>
            </select>
          </label>
          <label className="field-label">
            <span>Forbid Target Module or Package</span>
            <input
              type="text"
              value={targetValue}
              onChange={(e) => setTargetValue(e.target.value)}
              placeholder={targetKind === 'module' ? 'src/legacy' : 'cargo:sqlx'}
            />
          </label>
          <button
            type="button"
            className="c4-btn-primary"
            aria-label="Enable forbid-dependency"
            disabled={busy || !fromPrefix.trim() || !targetValue.trim()}
            onClick={() =>
              void runAction(() =>
                onInstallTemplate({
                  template: 'forbid-dependency',
                  from: fromPrefix.trim(),
                  ...(targetKind === 'module'
                    ? { to: targetValue.trim() }
                    : { to_external: targetValue.trim() }),
                }),
              )
            }
          >
            Enable Template
          </button>
        </div>
      </div>

      <div className="drawer-section">
        <h3>Dual-Verification Gate</h3>
        <label className="filter-toggle">
          <input
            type="checkbox"
            checked={allowGovEdits}
            onChange={(e) => setAllowGovEdits(e.target.checked)}
          />
          <span>Allow working-tree Governance edits</span>
        </label>
        <button
          type="button"
          className="c4-btn-primary"
          disabled={busy}
          onClick={() => void runAction(() => onRunVerify(allowGovEdits))}
        >
          Run Dual-Verification Gate
        </button>

        {lastVerification && (
          <div className="op-card">
            <div>
              <strong>
                Overall: {lastVerification.passed ? 'PASSED' : 'FAILED'}
              </strong>
            </div>
            <div>
              Governance: {lastVerification.governance.passed ? 'PASSED' : 'FAILED'}
            </div>
            <div>
              Semantic Gate: {lastVerification.semantic_gate.passed ? 'PASSED' : 'FAILED'}
            </div>
            <div>
              Behavioral Gate: {lastVerification.behavioral_gate.passed ? 'PASSED' : 'FAILED'} (
              {lastVerification.behavioral_gate.trust_status})
            </div>

            {lastVerification.governance.violations.length > 0 && (
              <ul className="compact-list">
                {lastVerification.governance.violations.map((gv, i) => (
                  <li key={`${gv.path}-${i}`}>
                    <strong>{gv.path}:</strong> {gv.message}
                  </li>
                ))}
              </ul>
            )}

            {lastVerification.semantic_gate.violations.length > 0 && (
              <ul className="compact-list">
                {lastVerification.semantic_gate.violations.map((sv, i) => (
                  <li key={`${sv.focus_node}-${i}`}>
                    <strong>{sv.severity}:</strong> {sv.message} (<code>{sv.focus_node}</code>)
                  </li>
                ))}
              </ul>
            )}

            {lastVerification.behavioral_gate.results.length > 0 && (
              <ul className="compact-list">
                {lastVerification.behavioral_gate.results.map((br, i) => (
                  <li key={`${br.command}-${i}`}>
                    <code>{br.command}</code> — {br.passed ? 'OK' : 'FAIL'} ({br.duration_ms}ms)
                  </li>
                ))}
              </ul>
            )}
          </div>
        )}
      </div>
    </aside>
  );
}
