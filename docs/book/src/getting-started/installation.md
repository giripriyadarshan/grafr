# Installation

Grafr is distributed as a single self-contained binary. There is nothing else to install:
the `tree-sitter` grammars, the RDF store, the SHACL engine, and the web studio are all
compiled in.

## Prebuilt binaries

Release builds are published for Linux (`x86_64`, `aarch64`), macOS (`aarch64`, `x86_64`),
and Windows (`x86_64`), with GitHub Artifact Attestations.

### macOS / Linux — Homebrew

```sh
brew install giripriyadarshan/tap/grafr
```

### Cargo — `cargo-binstall`

Installs the `grafr` binary from the matching prebuilt GitHub Release archive and falls back to
building from source on targets without a prebuilt archive:

```sh
cargo binstall grafr-cli
```

### macOS / Linux — shell installer

```sh
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/giripriyadarshan/grafr/releases/latest/download/grafr-cli-installer.sh | sh
```

### Windows — PowerShell installer

```powershell
powershell -ExecutionPolicy ByPass -c "irm https://github.com/giripriyadarshan/grafr/releases/latest/download/grafr-cli-installer.ps1 | iex"
```

### Windows — Scoop

```powershell
scoop bucket add giripriyadarshan https://github.com/giripriyadarshan/scoop-bucket
scoop install grafr
```

### Debian / Ubuntu — APT

```sh
sudo mkdir -p /usr/share/keyrings
curl -fsSL https://giripriyadarshan.github.io/apt-repo/public.gpg \
  | sudo gpg --dearmor -o /usr/share/keyrings/grafr-archive-keyring.gpg
echo "deb [arch=$(dpkg --print-architecture) signed-by=/usr/share/keyrings/grafr-archive-keyring.gpg] https://giripriyadarshan.github.io/apt-repo stable main" \
  | sudo tee /etc/apt/sources.list.d/grafr.list
sudo apt-get update && sudo apt-get install -y grafr
```

### Fedora / RHEL / openSUSE — RPM

```sh
# Fedora / RHEL / Rocky / AlmaLinux (dnf)
sudo curl -fsSL https://giripriyadarshan.github.io/rpm-repo/grafr.repo -o /etc/yum.repos.d/grafr.repo
sudo dnf install -y grafr

# openSUSE (zypper)
sudo rpm --import https://giripriyadarshan.github.io/rpm-repo/public.gpg
sudo zypper addrepo -f https://giripriyadarshan.github.io/rpm-repo/\$basearch grafr
sudo zypper install -y grafr
```

### Arch Linux — Pacman repository

Add the signed Pacman repository (see [`giripriyadarshan/arch-repo`](https://github.com/giripriyadarshan/arch-repo), which also hosts an updated `PKGBUILD` while AUR account registration is paused):

```sh
curl -fsSL https://giripriyadarshan.github.io/arch-repo/public.gpg | sudo pacman-key --add -
sudo pacman-key --lsign-key CED6C117CF32AC79EDBDF3193A34B258F6DA2BBB
```

Add to `/etc/pacman.conf`:

```ini
[grafr]
Server = https://giripriyadarshan.github.io/arch-repo/$arch
```

Then install:

```sh
sudo pacman -Syu grafr
```

### Verifying a download

Every release artifact has a GitHub build-provenance attestation. With the GitHub CLI:

```sh
gh attestation verify grafr-cli-x86_64-unknown-linux-gnu.tar.xz --repo giripriyadarshan/grafr
```

## Building from source

### From crates.io

Installs the `grafr` binary from the `grafr-cli` package. The Visual Graph Studio bundle is
pre-embedded in the published crate, so Node.js is not required — only a Rust toolchain at
**1.91 or newer** and native C/C++ build dependencies (`clang`, `libclang`, `cmake`, and a C/C++
compiler for RocksDB/`oxigraph` and `tree-sitter`):

```sh
cargo install grafr-cli
```

### From a Git checkout

You need a Rust toolchain at **1.91 or newer** (the workspace `rust-version`) and **Node.js 22+ / `npm`** (used automatically by `grafr-server`'s `build.rs` to build and embed the Visual Graph Studio bundle in `web/dist`).

```sh
git clone https://github.com/giripriyadarshan/grafr
cd grafr

# Optional: build the Visual Graph Studio bundle upfront (`cargo build` also runs this via build.rs)
(cd web && npm ci && npm run build)

cargo build --release -p grafr-cli
./target/release/grafr --version
```

## Installing a pinned or older release line

Unversioned channels (`releases/latest`, Homebrew, Scoop, and Arch Pacman) always track the
highest stable release and are intentionally never downgraded when a backport patch is
published for an older release line. To pin a specific version (for example `0.1.2`):

```sh
# Cargo (crates.io)
cargo install grafr-cli --version 0.1.2

# Debian / Ubuntu (APT — version-aware repository)
sudo apt-get install -y grafr=0.1.2-1

# Fedora / RHEL (DNF — version-aware repository)
sudo dnf install -y grafr-0.1.2

# macOS / Linux (Shell installer pinned to a release tag)
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/giripriyadarshan/grafr/releases/download/v0.1.2/grafr-cli-installer.sh | sh
```

On Windows PowerShell, replace `releases/latest/download/` with `releases/download/v0.1.2/`:

```powershell
powershell -ExecutionPolicy ByPass -c "irm https://github.com/giripriyadarshan/grafr/releases/download/v0.1.2/grafr-cli-installer.ps1 | iex"
```

## Check the installation

```sh
grafr --version
grafr --help
```

Next: [Quickstart](quickstart.md).
