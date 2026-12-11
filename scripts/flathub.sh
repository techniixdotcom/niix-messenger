#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$(pwd)"
# shellcheck source=scripts/version.sh
source "$ROOT/scripts/version.sh"

fail() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

usage() {
    cat >&2 <<'EOF'
usage: scripts/flathub.sh [--build]

Writes the Flathub submission into flathub/:
  app.niix.NiiX.yml     the manifest, building the tagged commit v<version> from GitHub
  cargo-sources.json    every crate in Cargo.lock, so Flathub builds without the network
Flathub builds offline from a tag, so publish the release first (./BUILD.sh).
  --build  Also builds the manifest here with flatpak-builder, to check it works.

Then fork https://github.com/flathub/flathub, add both files on a new branch named
app.niix.NiiX, and open a pull request against its new-pr branch.
EOF
    exit 2
}

BUILD=0
case "${1:-}" in
    "") ;;
    --build) BUILD=1 ;;
    *) usage ;;
esac
[ $# -le 1 ] || usage

command -v git >/dev/null || fail "git is not installed."
command -v python3 >/dev/null || fail "python3 is not installed."
command -v curl >/dev/null || fail "curl is not installed."

APP_ID=app.niix.NiiX
GENERATOR_COMMIT=9d86d336a39b9af38b86f114b6ce5820fe260f91
GENERATOR_SHA256=0a2db6be87d75910facef28ab46d4d6460802e8419ab850d0caa6a364d26b380
VERSION="$(current_version)"
valid_version "$VERSION" || fail "The version in Cargo.toml ($VERSION) must be like 1.2.3."
TAG="v$VERSION"
if [ -n "${NIIX_REPO:-}" ]; then
    URL="https://github.com/$NIIX_REPO"
else
    URL="$(git remote get-url origin 2>/dev/null)" || fail "Set NIIX_REPO to owner/name (./BUILD.sh does)."
fi
case "$URL" in
    git@github.com:*) URL="https://github.com/${URL#git@github.com:}" ;;
esac
URL="${URL%.git}.git"
[[ "$URL" =~ ^https://github\.com/[A-Za-z0-9-]+/[A-Za-z0-9._-]+\.git$ ]] || fail "origin ($URL) must be a GitHub repository."
COMMIT="$(git ls-remote "$URL" "refs/tags/$TAG^{}" | cut -f1)"
[ -n "$COMMIT" ] || COMMIT="$(git ls-remote "$URL" "refs/tags/$TAG" | cut -f1)"
[ -n "$COMMIT" ] || fail "$TAG is not on GitHub yet. Publish the release first (./BUILD.sh, option 2 or 11)."
HOMEPAGE="${URL%.git}"

OUT="$ROOT/flathub"
mkdir -p "$OUT"
TOOLS="$ROOT/.release/flatpak-builder-tools"
python3 -m venv "$TOOLS/venv" >/dev/null 2>&1 || fail "Could not make a Python virtual environment (install python3-venv)."
"$TOOLS/venv/bin/pip" install --quiet --upgrade aiohttp tomlkit >/dev/null || fail "Could not install the generator's Python packages."
curl -fsSL --proto '=https' --tlsv1.2 -o "$TOOLS/flatpak-cargo-generator.py" \
    "https://raw.githubusercontent.com/flatpak/flatpak-builder-tools/$GENERATOR_COMMIT/cargo/flatpak-cargo-generator.py" ||
    fail "Could not download flatpak-cargo-generator.py."
[ "$(sha256sum "$TOOLS/flatpak-cargo-generator.py" | cut -d' ' -f1)" = "$GENERATOR_SHA256" ] ||
    fail "flatpak-cargo-generator.py is not the reviewed copy (its SHA-256 differs). Nothing was run."
printf '==> Listing the crates\n'
"$TOOLS/venv/bin/python" "$TOOLS/flatpak-cargo-generator.py" Cargo.lock -o "$OUT/cargo-sources.json" ||
    fail "Could not list the crates."

printf '==> Writing the manifest\n'
python3 - "$ROOT/packaging/flatpak/$APP_ID.yml" "$OUT/$APP_ID.yml" "$URL" "$TAG" "$COMMIT" "$HOMEPAGE" <<'PY'
import sys

source, target, url, tag, commit, homepage = sys.argv[1:]
text = open(source, encoding="utf-8").read()
replacements = [
    (
        "      # Cargo fetches the crates (each checked against Cargo.lock) while building.\n"
        "      build-args:\n"
        "        - --share=network\n",
        "      # The crates come from cargo-sources.json: nothing is fetched while building.\n",
    ),
    (
        "        PROTOC: /app/bin/protoc\n",
        f"        PROTOC: /app/bin/protoc\n        NIIX_HOMEPAGE: {homepage}\n",
    ),
    (
        "      - cargo build --release --locked -p niix-linux\n",
        "      - cargo --offline build --release --locked -p niix-linux\n",
    ),
]
for old, new in replacements:
    if text.count(old) != 1:
        sys.exit(f"the manifest has changed; update flathub.sh: {old.strip()!r}")
    text = text.replace(old, new)
start = text.find("      - type: dir\n")
if start < 0:
    sys.exit("the manifest has changed; update flathub.sh: no local source")
text = text[:start] + (
    "      - type: git\n"
    f"        url: {url}\n"
    f"        tag: {tag}\n"
    f"        commit: {commit}\n"
    "      - cargo-sources.json\n"
)
open(target, "w", encoding="utf-8").write(text)
PY

printf 'Written:\n  %s\n  %s\n' "$OUT/$APP_ID.yml" "$OUT/cargo-sources.json"
if [ "$BUILD" = 1 ]; then
    command -v flatpak-builder >/dev/null || fail "flatpak-builder is not installed."
    flatpak --user remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
    printf '==> Building it as Flathub would\n'
    (cd "$OUT" && flatpak-builder --user --install-deps-from=flathub --force-clean --sandbox \
        --state-dir="$ROOT/.release/flathub-state" "$ROOT/.release/flathub-build" "$APP_ID.yml")
    printf 'The Flathub manifest builds.\n'
fi
