#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT="$(pwd)"

APP_ID=app.niix.NiiX
BRANCH=stable
FLATHUB_REPO=https://dl.flathub.org/repo/flathub.flatpakrepo
WORK="$ROOT/.release"
DIST="$ROOT/dist"

fail() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

step() {
    printf '\n==> %s\n' "$1"
}

usage() {
    cat >&2 <<'EOF'
usage: scripts/release.sh apk|flatpak|both|play [--prerelease] [--publish]

  apk           Build the signed Android release and its signed update notice.
  flatpak       Build the Linux Flatpak into the signed Flatpak repository, and a bundle.
  both          Both of the above.
  play          Build the signed bundle for Google Play (no updater), to upload in the
                Play Console by hand. Never published here.
  --prerelease  A test version: its GitHub release is marked as a pre-release, and its
                update notice goes to the pre-release channel, so only phones with
                "Include pre-releases" on are offered it.
  --publish     Build for publishing: the published Flatpak repository is fetched first, so
                the new version is added to it, and the release must not exist yet.
                ./BUILD.sh then pushes the source and publishes what is listed in
                .release/files (the GitHub release and the Flatpak repository on GitHub Pages).

Settings, from the environment:
  NIIX_REPO            owner/name of the GitHub repository (default: the one gh sees here)
  NIIX_NOTES           one line of release notes (default: "NiiX <version>")
  NIIX_UPDATE_SECRET   apk: the update key made with niix-release keygen
  NIIX_UPDATE_STANDBY  apk: the standby key's public half (niix-release public-key <its file>);
                       its secret half is kept offline, apart, to sign updates if the update
                       key is ever lost
  NIIX_KEYSTORE, NIIX_KEYSTORE_PASSWORD, NIIX_KEY_ALIAS, NIIX_KEY_PASSWORD
                       apk: the Android signing key (see build-android.sh)
  NIIX_GPG_KEY         flatpak: the GPG key id that signs the Flatpak repository
EOF
    exit 2
}

MODE="${1:-}"
PUBLISH=0
PRERELEASE=0
case "$MODE" in
    apk|flatpak|both|play) ;;
    *) usage ;;
esac
shift
for option in "$@"; do
    case "$option" in
        --publish) PUBLISH=1 ;;
        --prerelease) PRERELEASE=1 ;;
        *) usage ;;
    esac
done
if [ "$MODE" = play ] && [ "$PUBLISH" = 1 ]; then
    fail "A Play bundle is uploaded in the Play Console, not published from here. Leave out --publish."
fi

want_apk() { [ "$MODE" = apk ] || [ "$MODE" = both ]; }
want_flatpak() { [ "$MODE" = flatpak ] || [ "$MODE" = both ]; }
want_play() { [ "$MODE" = play ]; }

need() {
    command -v "$1" >/dev/null || fail "$1 is not installed. $2"
}

need cargo "See https://rustup.rs"
need git "Install it with your package manager."
if [ "$PUBLISH" = 1 ] || [ -z "${NIIX_REPO:-}" ]; then
    need gh "See https://cli.github.com"
fi
need base64 "Install coreutils."
if want_flatpak; then
    need flatpak "Install it with your package manager."
    need flatpak-builder "Install it with your package manager."
    need gpg "Install GnuPG with your package manager."
fi

VERSION="$(sed -n '/^version = "/{s/^version = "\(.*\)"$/\1/p;q}' Cargo.toml)"
[[ "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "The version in Cargo.toml ($VERSION) must be like 1.2.3."
TAG="v$VERSION"

REPO="${NIIX_REPO:-}"
if [ -z "$REPO" ]; then
    REPO="$(gh repo view --json nameWithOwner --jq .nameWithOwner 2>/dev/null)" ||
        fail "Set NIIX_REPO to owner/name (./BUILD.sh does), or run this inside a clone of the GitHub repository."
fi
[[ "$REPO" =~ ^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$ ]] || fail "NIIX_REPO ($REPO) must be owner/name."
OWNER="${REPO%%/*}"
NAME="${REPO#*/}"
HOMEPAGE="https://github.com/$REPO"
PAGES="https://${OWNER,,}.github.io/$NAME"
FLATPAK_URL="$PAGES/repo/"
NOTICE_NAME=niix-android.notice
NOTICE_URL="https://github.com/$REPO/releases/latest/download/$NOTICE_NAME"
# Pre-releases are never "latest", so their notice lives in a release of its own that stays put.
PRE_TAG=prerelease-channel
PRE_NOTICE_NAME=niix-android-pre.notice
PRE_NOTICE_URL="https://github.com/$REPO/releases/download/$PRE_TAG/$PRE_NOTICE_NAME"
APK_NAME="NiiX-$VERSION.apk"
APK_URL="https://github.com/$REPO/releases/download/$TAG/$APK_NAME"

NOTES="${NIIX_NOTES:-NiiX $VERSION}"
case "$NOTES" in
    *$'\n'* | *$'\r'*) fail "NIIX_NOTES must be one line." ;;
esac
[ -n "$NOTES" ] || fail "NIIX_NOTES is empty."

if want_play; then
    [ -n "${NIIX_KEYSTORE:-}" ] || fail "A Play bundle needs NIIX_KEYSTORE, NIIX_KEYSTORE_PASSWORD and NIIX_KEY_ALIAS (see build-android.sh)."
fi
if want_apk; then
    [ -n "${NIIX_UPDATE_SECRET:-}" ] || fail "An apk release needs NIIX_UPDATE_SECRET. Make the keys with: ./BUILD.sh --create-keys"
    [ -f "$NIIX_UPDATE_SECRET" ] || fail "NIIX_UPDATE_SECRET ($NIIX_UPDATE_SECRET) does not exist."
    [ -n "${NIIX_UPDATE_STANDBY:-}" ] || fail "An apk release needs NIIX_UPDATE_STANDBY, the standby key's public half. Make the keys with: ./BUILD.sh --create-keys"
fi
if want_flatpak; then
    [ -n "${NIIX_GPG_KEY:-}" ] || fail "A flatpak release needs NIIX_GPG_KEY, the id of the GPG key that signs the repository. Make the keys with: ./BUILD.sh --create-keys"
    gpg --batch --list-secret-keys "$NIIX_GPG_KEY" >/dev/null 2>&1 || fail "There is no GPG secret key $NIIX_GPG_KEY."
fi

if [ "$PUBLISH" = 1 ]; then
    gh auth status >/dev/null 2>&1 || fail "gh is not signed in. Run: gh auth login"
    if gh release view "$TAG" --repo "$REPO" >/dev/null 2>&1; then
        fail "Release $TAG already exists. Raise the version in Cargo.toml."
    fi
fi

mkdir -p "$WORK" "$DIST"
rm -f "$DIST"/* "$WORK/files"
FILES=()

if want_apk; then
    step "Building the Android release $VERSION"
    UPDATE_KEY="$(cargo run -q --release -p niix-release -- public-key "$NIIX_UPDATE_SECRET")"
    [ "$UPDATE_KEY" != "$NIIX_UPDATE_STANDBY" ] || fail "The standby key must be a different key from the update key."
    NIIX_UPDATE_KEY="$UPDATE_KEY" NIIX_UPDATE_STANDBY_KEY="$NIIX_UPDATE_STANDBY" \
        NIIX_UPDATE_URL="$NOTICE_URL" NIIX_UPDATE_PRE_URL="$PRE_NOTICE_URL" scripts/build-android.sh release
    APK="$ROOT/android/app/build/outputs/apk/full/release/app-full-release.apk"
    [ -f "$APK" ] || fail "The release apk was not built."
    if command -v apksigner >/dev/null; then
        apksigner verify "$APK" >/dev/null || fail "The apk's signature does not verify."
    fi
    cp "$APK" "$DIST/$APK_NAME"

    step "Signing the update notice"
    SIGNED_NOTICE="$NOTICE_NAME"
    [ "$PRERELEASE" = 0 ] || SIGNED_NOTICE="$PRE_NOTICE_NAME"
    cargo run -q --release -p niix-release -- \
        sign "$NIIX_UPDATE_SECRET" android "$VERSION" "$APK_URL" "$DIST/$APK_NAME" "$NOTES" "$DIST/$SIGNED_NOTICE"
    cargo run -q --release -p niix-release -- verify "$UPDATE_KEY" "$DIST/$SIGNED_NOTICE"
    FILES+=("$DIST/$APK_NAME" "$DIST/$SIGNED_NOTICE")
fi

if want_play; then
    step "Building the Google Play bundle $VERSION"
    scripts/build-android.sh play
    AAB="$ROOT/android/app/build/outputs/bundle/playRelease/app-play-release.aab"
    [ -f "$AAB" ] || fail "The Play bundle was not built."
    cp "$AAB" "$DIST/NiiX-$VERSION.aab"
    FILES+=("$DIST/NiiX-$VERSION.aab")
fi

if want_flatpak; then
    PAGES_DIR="$WORK/pages"
    if [ "$PUBLISH" = 1 ]; then
        step "Fetching the published Flatpak repository"
        rm -rf "$PAGES_DIR"
        ORIGIN_URL="https://github.com/$REPO.git"
        gh auth setup-git >/dev/null 2>&1 || true
        if git ls-remote --exit-code --heads "$ORIGIN_URL" gh-pages >/dev/null 2>&1; then
            git clone --quiet --depth 1 --branch gh-pages "$ORIGIN_URL" "$PAGES_DIR"
        else
            mkdir -p "$PAGES_DIR"
            git -C "$PAGES_DIR" init --quiet -b gh-pages
            git -C "$PAGES_DIR" remote add origin "$ORIGIN_URL"
        fi
    fi
    mkdir -p "$PAGES_DIR"
    FLATPAK_REPO="$PAGES_DIR/repo"
    if [ -f "$FLATPAK_REPO/config" ]; then
        # The published repository comes back through git, which keeps no empty folders, and
        # OSTree refuses to open a repository without these.
        mkdir -p "$FLATPAK_REPO/objects" "$FLATPAK_REPO/refs/heads" "$FLATPAK_REPO/refs/remotes" \
            "$FLATPAK_REPO/refs/mirrors" "$FLATPAK_REPO/tmp/cache" "$FLATPAK_REPO/state" \
            "$FLATPAK_REPO/extensions"
    fi

    step "Building the Flatpak $VERSION"
    flatpak --user remote-add --if-not-exists flathub "$FLATHUB_REPO"
    MANIFEST="$WORK/$APP_ID.yml"
    sed -e "s|^\(        path: \)\.\./\.\.$|\1$ROOT|" \
        -e "s|^\(        PROTOC: /app/bin/protoc\)$|\1\n        NIIX_HOMEPAGE: $HOMEPAGE|" \
        "packaging/flatpak/$APP_ID.yml" >"$MANIFEST"
    grep -q "path: $ROOT\$" "$MANIFEST" || fail "Could not point the manifest at the source."
    grep -q "NIIX_HOMEPAGE: $HOMEPAGE\$" "$MANIFEST" || fail "Could not set the homepage in the manifest."
    # The key may live in a keyring of its own (./BUILD.sh keeps it with the other keys).
    GPG_HOME=()
    [ -z "${GNUPGHOME:-}" ] || GPG_HOME=(--gpg-homedir="$GNUPGHOME")
    flatpak-builder --user --install-deps-from=flathub --force-clean \
        --state-dir="$WORK/flatpak-builder" --default-branch="$BRANCH" \
        --gpg-sign="$NIIX_GPG_KEY" "${GPG_HOME[@]}" --repo="$FLATPAK_REPO" \
        "$WORK/build" "$MANIFEST"
    flatpak build-update-repo --gpg-sign="$NIIX_GPG_KEY" "${GPG_HOME[@]}" --generate-static-deltas \
        --prune --prune-depth=5 --title=NiiX --default-branch="$BRANCH" "$FLATPAK_REPO"

    gpg --batch --export "$NIIX_GPG_KEY" >"$WORK/niix.gpg"
    [ -s "$WORK/niix.gpg" ] || fail "Could not export the public GPG key."
    GPG_KEY_TEXT="$(base64 -w 0 "$WORK/niix.gpg")"

    ARCH="$(flatpak --default-arch)"
    BUNDLE="$DIST/NiiX-$VERSION-$ARCH.flatpak"
    flatpak build-bundle --repo-url="$FLATPAK_URL" --runtime-repo="$FLATHUB_REPO" \
        --gpg-keys="$WORK/niix.gpg" "$FLATPAK_REPO" "$BUNDLE" "$APP_ID" "$BRANCH"
    FILES+=("$BUNDLE")

    cp "packaging/flatpak/$APP_ID.svg" "$PAGES_DIR/$APP_ID.svg"
    cat >"$PAGES_DIR/niix.flatpakrepo" <<EOF
[Flatpak Repo]
Title=NiiX
Url=$FLATPAK_URL
Homepage=$HOMEPAGE
Comment=NiiX for Linux
Icon=$PAGES/$APP_ID.svg
GPGKey=$GPG_KEY_TEXT
EOF
    cat >"$PAGES_DIR/$APP_ID.flatpakref" <<EOF
[Flatpak Ref]
Name=$APP_ID
Branch=$BRANCH
Title=NiiX
Url=$FLATPAK_URL
SuggestRemoteName=niix
RuntimeRepo=$FLATHUB_REPO
IsRuntime=false
Homepage=$HOMEPAGE
Icon=$PAGES/$APP_ID.svg
GPGKey=$GPG_KEY_TEXT
EOF
    cat >"$PAGES_DIR/index.html" <<EOF
<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>NiiX for Linux</title>
<style>
body { font: 16px/1.5 system-ui, sans-serif; max-width: 42rem; margin: 3rem auto; padding: 0 1rem; color: #222; }
code { display: block; background: #f3f3f3; padding: .75rem 1rem; border-radius: 8px; overflow-x: auto; }
</style>
</head>
<body>
<h1>NiiX for Linux</h1>
<p>Version $VERSION. Install it with Flatpak; it updates itself from here.</p>
<code>flatpak install --user $PAGES/$APP_ID.flatpakref</code>
<p>Or add the repository and install from it:</p>
<code>flatpak remote-add --user --if-not-exists niix $PAGES/niix.flatpakrepo<br>flatpak install --user niix $APP_ID</code>
<p><a href="$HOMEPAGE">Source and releases</a></p>
</body>
</html>
EOF
    touch "$PAGES_DIR/.nojekyll"
fi

step "Built"
for file in "${FILES[@]}"; do
    printf '  %s\n' "$file"
done
# What ./BUILD.sh publishes.
printf '%s\n' "${FILES[@]}" >"$WORK/files"
if [ "$PUBLISH" = 1 ]; then
    printf '\nReady to publish: ./BUILD.sh pushes the source, then publishes these.\n'
fi
