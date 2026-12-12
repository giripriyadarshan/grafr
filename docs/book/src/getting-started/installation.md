# Installation

Grafr is distributed as a single self-contained binary. There is nothing else to install:
the `tree-sitter` grammars, the RDF store, the SHACL engine, and the web studio are all
compiled in.

## Prebuilt binaries

Release builds are published for Linux (`x86_64`, `aarch64`), macOS (`aarch64`, `x86_64`),
and Windows (`x86_64`), with GitHub Artifact Attestations.

### macOS / Linux — Homebrew

```sh
brew install grafr-dev/tap/grafr
```

### macOS / Linux — shell installer

```sh
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/grafr-dev/grafr/releases/latest/download/grafr-installer.sh | sh
```

### Windows — PowerShell installer

```powershell
powershell -ExecutionPolicy ByPass -c "irm https://github.com/grafr-dev/grafr/releases/latest/download/grafr-installer.ps1 | iex"
```

### Verifying a download

Every release artifact has a GitHub build-provenance attestation. With the GitHub CLI:

```sh
gh attestation verify grafr-x86_64-unknown-linux-gnu.tar.xz --repo grafr-dev/grafr
```

## Building from source

You need a Rust toolchain at **1.91 or newer** (the workspace `rust-version`) and Node.js (to build the embedded web
studio).

```sh
git clone https://github.com/grafr-dev/grafr
cd grafr

# Build the Visual Graph Studio bundle that gets embedded into release binaries
(cd web && npm ci && npm run build)

cargo build --release -p grafr-cli
./target/release/grafr --version
```

## Check the installation

```sh
grafr --version
grafr --help
```

Next: [Quickstart](quickstart.md).
