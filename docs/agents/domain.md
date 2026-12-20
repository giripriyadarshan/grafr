# Domain Docs

How the engineering skills should consume this repo's domain documentation when exploring and implementing the codebase.

## Before exploring, read these

- **`GLOSSARY.md`** at the repo root
- **`docs/adr/`**: read ADRs (`0001` through `0008`) that touch the area you're working in
- **`BLUEPRINT.md`**: engineering reference accompanying the spec

## File structure

Single-context repo:

```
/
├── GLOSSARY.md
├── BLUEPRINT.md
├── docs/adr/
│   ├── 0001-external-agents-own-code-edits.md
│   ├── 0002-w3c-rdf11-closed-ontology-explicit-materialization.md
│   ├── 0003-ephemeral-change-plans-over-state-snapshots.md
│   ├── 0004-two-pass-tree-sitter-with-edge-confidence.md
│   ├── 0005-write-through-git-files-and-daemon-owned-cache.md
│   ├── 0006-interface-fingerprints-and-curation-protection.md
│   ├── 0007-single-hierarchical-canvas-over-webgl-overview.md
│   └── 0008-verified-zero-ffi-policy-kernel.md
└── crates/ & web/
```

## Use the glossary's vocabulary

When your output names a domain concept (in a module, CLI/API type, error diagnostic, or test name), use the term as defined in `GLOSSARY.md`. Avoid synonyms that `GLOSSARY.md` explicitly rejects.
