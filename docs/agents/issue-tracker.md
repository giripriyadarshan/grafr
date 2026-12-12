# Issue tracker: Local Markdown (`.spec/`)

Issues and specs for this repo live as local markdown files under `/home/gp/Projects/grafr/.spec/` (gitignored).

## Conventions

- The spec is `/home/gp/Projects/grafr/.spec/spec.md`
- Implementation tickets are one file per ticket at `/home/gp/Projects/grafr/.spec/issues/<NN>-<slug>.md`, numbered from `01`, never a single combined tickets file
- Triage/lifecycle state is recorded on a `**Status:**` line near the top of each ticket file (`ready-for-agent`, `claimed`, `resolved`)
- Blocking dependencies are recorded on a `**Blocked by:**` line near the top of each ticket file
- Resolution notes and commit pointers append to the bottom under a `## Resolution` or `## Comments` heading, with all acceptance checkboxes checked (`- [x]`) and `**Status:** resolved`
