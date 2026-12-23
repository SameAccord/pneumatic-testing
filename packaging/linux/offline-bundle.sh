#!/usr/bin/env bash
# Builds a self-contained tar.gz of Pneumatic for Linux machines with no internet access,
# and optionally a source tarball that builds offline. The Linux twin of
# packaging/windows/offline-bundle.ps1; see docs/locked-down-machines.md.
#
#   packaging/linux/offline-bundle.sh [--skip-build] [--source] [--no-sbom] [--out DIR] [--version V]
#
# The bundle holds bin/ (the seven binaries), docs/, licenses/, sbom/ (CycloneDX JSON, needs
# cargo-cyclonedx), examples/, install.sh and SHA256SUMS.txt. install.sh copies it to
# ~/.local/share/pneumatic (or --prefix DIR) and links the binaries into ~/.local/bin.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
cd "$repo"
version=$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' Cargo.toml | head -1)
out="$repo/target/offline"
skip_build=0 source=0 no_sbom=0
while [ $# -gt 0 ]; do
  case "$1" in
    --skip-build) skip_build=1 ;;
    --source) source=1 ;;
    --no-sbom) no_sbom=1 ;;
    --out) out=$2; shift ;;
    --version) version=$2; shift ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift
done
mkdir -p "$out"
out=$(cd "$out" && pwd)
target_dir=${CARGO_TARGET_DIR:-$repo/target}
bins="pneumatic-mcp pneumatic-codegen pneumatic-monitor pneumatic-webdriver pneumatic-watch pneumatic-drill pneumatic-doctor"
features=monitor,mssql
exe=""
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) exe=.exe ;; esac
host=$(rustc -vV | sed -n 's/^host: //p')

if [ "$skip_build" = 0 ]; then
  args=()
  for b in $bins; do args+=(--bin "$b"); done
  cargo build --release --locked --features "$features" "${args[@]}"
fi

name="pneumatic-$version-$host-offline"
stage="$out/$name"
rm -rf "$stage"
mkdir -p "$stage"/{bin,docs,licenses,sbom,examples}
for b in $bins; do
  f="$target_dir/release/$b$exe"
  [ -f "$f" ] || { echo "$f is missing (build it, or drop --skip-build)" >&2; exit 1; }
  cp "$f" "$stage/bin/"
done
cp README.md SECURITY.md docs/*.md "$stage/docs/"
cp LICENSE-MIT LICENSE-APACHE THIRD-PARTY-NOTICES.txt "$stage/licenses/"
cp vendor/axe-core-LICENSE "$stage/licenses/axe-core-LICENSE-MPL-2.0"
cp examples/monitor/checks.yaml "$stage/examples/checks.example.yaml"

if command -v cargo-cyclonedx > /dev/null; then
  cargo cyclonedx --format json --describe binaries --features "$features" \
    --target "$host" --spec-version 1.5 --no-build-deps
  for f in "$repo"/*.cdx.json "$repo"/pneumatic_test/*.cdx.json; do
    [ -f "$f" ] || continue
    keep=0
    for b in $bins; do case "$(basename "$f")" in "$b"_*) keep=1 ;; esac; done
    if [ "$keep" = 1 ]; then mv "$f" "$stage/sbom/"; else rm -f "$f"; fi
  done
  ls "$stage"/sbom/*.cdx.json > /dev/null 2>&1 || { echo "no SBOM written" >&2; exit 1; }
elif [ "$no_sbom" = 1 ]; then
  echo "warning: cargo-cyclonedx not found: no SBOM in the bundle (--no-sbom)" >&2
else
  echo "cargo-cyclonedx not found: cargo install cargo-cyclonedx --locked, or pass --no-sbom" >&2
  exit 1
fi

{
  echo "Pneumatic $version ($host, offline bundle)"
  echo "commit: $(git rev-parse HEAD 2>/dev/null || echo unknown)"
  echo "built: $(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "rustc: $(rustc --version)"
} > "$stage/VERSION.txt"

cat > "$stage/install.sh" <<'EOF'
#!/usr/bin/env bash
# Install this offline bundle: checks SHA256SUMS.txt, copies it to ~/.local/share/pneumatic
# (or --prefix DIR) and links the binaries into ~/.local/bin (or --bin-dir DIR).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
prefix="$HOME/.local/share/pneumatic"
bindir="$HOME/.local/bin"
while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) prefix=$2; shift ;;
    --bin-dir) bindir=$2; shift ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
  shift
done
(cd "$here" && sha256sum --quiet -c SHA256SUMS.txt) || { echo "the bundle does not match SHA256SUMS.txt; not installing" >&2; exit 1; }
# a file the list does not have would be copied with the rest
unlisted=$(cd "$here" && comm -23 \
  <(find bin docs licenses sbom examples ! -type d | LC_ALL=C sort) \
  <(sed 's/^[0-9a-f]\{64\} [ *]//' SHA256SUMS.txt | LC_ALL=C sort))
[ -z "$unlisted" ] || { printf 'not in SHA256SUMS.txt, not installing:\n%s\n' "$unlisted" >&2; exit 1; }
mkdir -p "$prefix" "$bindir"
cp -R "$here"/bin "$here"/docs "$here"/licenses "$here"/sbom "$here"/examples "$here"/VERSION.txt "$prefix"/
for f in "$prefix"/bin/*; do chmod +x "$f"; ln -sf "$f" "$bindir/$(basename "$f")"; done
echo "installed to $prefix; binaries linked in $bindir (put it on PATH if it is not)"
echo "next: pneumatic-doctor"
EOF
chmod +x "$stage/install.sh"

(cd "$stage" && find . -type f ! -name SHA256SUMS.txt | sed 's|^\./||' | LC_ALL=C sort | xargs sha256sum > SHA256SUMS.txt)
tar -czf "$out/$name.tar.gz" -C "$out" "$name"
(cd "$out" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
echo "wrote $out/$name.tar.gz"

if [ "$source" = 1 ]; then
  src_name="pneumatic-$version-source-offline"
  src="$out/$src_name"
  rm -rf "$src"
  mkdir -p "$src"
  git archive --format=tar HEAD | tar -xf - -C "$src"
  (
    cd "$src"
    mkdir -p .cargo
    cargo vendor --locked --versioned-dirs vendor-crates > .cargo/config.toml
    printf 'Building without network access:\n\n    cargo build --release --offline --locked --features monitor,mssql\n' > BUILD-OFFLINE.txt
  )
  tar -czf "$out/$src_name.tar.gz" -C "$out" "$src_name"
  (cd "$out" && sha256sum "$src_name.tar.gz" > "$src_name.tar.gz.sha256")
  rm -rf "$src"
  echo "wrote $out/$src_name.tar.gz"
fi
