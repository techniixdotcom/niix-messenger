#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")"
ROOT="$(pwd)"

if [ "$(id -u)" = 0 ]; then
  echo "error: don't run this as root (or with sudo). It asks for sudo itself, only to install" >&2
  echo "       packages; the toolchain and the keys belong in your own home folder." >&2
  exit 1
fi

TOOLCHAIN="${NIIX_TOOLCHAIN_DIR:-$HOME/.niix-toolchain}"
DEFAULT_REPO="techniixdotcom/niix-messenger"
CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/niix-rs"
mkdir -p "$TOOLCHAIN" "$CONFIG_DIR"

LOG_FILE="$ROOT/build.log"
if ! : > "$LOG_FILE" 2>/dev/null; then
  echo "error: cannot write the log file at $LOG_FILE" >&2
  echo "       Check the folder is writable and that no root-owned build.log is left over:" >&2
  echo "         ls -l $LOG_FILE" >&2
  exit 1
fi
if command -v stdbuf >/dev/null 2>&1; then
  exec > >(stdbuf -oL -eL tee "$LOG_FILE") 2>&1
else
  exec > >(tee "$LOG_FILE") 2>&1
fi

die() {
  printf 'error: %s\n' "$1" >&2
  shift || true
  local line
  for line in "$@"; do printf '       %s\n' "$line" >&2; done
  exit 1
}

on_exit() {
  local status=$?
  if [ "$status" -ne 0 ]; then
    printf '\nStopped (exit %s). Everything printed is also in %s\n' "$status" "$LOG_FILE" >&2
  fi
}
trap on_exit EXIT

on_error() {
  local status="$1" line="$2" command="$3"
  [ "$BASHPID" = "$$" ] || return 0
  printf 'error: BUILD.sh line %s stopped with exit %s at: %s\n' "$line" "$status" "$command" >&2
}
set -E
trap 'on_error "$?" "$LINENO" "$BASH_COMMAND"' ERR

KEYS_HOME="${KEYS_HOME:-$HOME/.keys}"
if [ ! -f "$ROOT/scripts/android-keys.sh" ]; then
  echo "error: scripts/android-keys.sh is missing. Unzip the whole project into an empty folder." >&2
  exit 1
fi
# shellcheck source=scripts/android-keys.sh
source "$ROOT/scripts/android-keys.sh"
# shellcheck source=scripts/version.sh
source "$ROOT/scripts/version.sh"

say() { ak_say "$@"; }
warn() { ak_warn "$@"; }
ask() { ak_ask "$@"; }
ask_no() { ak_yes "$@"; }

ask_yes() {
  local answer
  ak_ask "$1 [Y/n] " answer
  [[ ! "$answer" =~ ^[Nn] ]]
}

has_tty() {
  { true > /dev/tty; } 2>/dev/null
}

on_tty() {
  if has_tty; then
    "$@" < /dev/tty > /dev/tty 2>&1
  else
    "$@"
  fi
}

remembered() {
  local file="$CONFIG_DIR/$1"
  [ -f "$file" ] && head -n 1 "$file"
}

remember() {
  ( umask 077; printf '%s\n' "$2" > "$CONFIG_DIR/$1" )
}

default_repo() {
  remembered repo || printf '%s' "$DEFAULT_REPO"
}

usage() {
  cat <<'USAGE'
NiiX build script. Run it with no arguments for a menu, or give one of these:

  --setup              Install everything the other options need, and nothing else.
  --release            Build the signed Android release APK (into dist/).
  --publish            Build it, push the source to GitHub, then publish the release with
                       the APK and its signed update notice.
  --prerelease         The same, as a pre-release. Only phones with "Include pre-releases"
                       on are told about it.
  --debug              Build a debug APK. No signing key needed.
  --set-version        Set the version for the next release, and nothing else.
  --install            Install the newest built APK on the phone connected over USB.
  --device-tests       Build the debug APK, install it on the phone, start it and watch it
                       for 30 seconds.
  --test               Formatting, lints and every test.
  --run                Build and start the Linux app from source.
  --play-bundle        Build the Google Play bundle (.aab).
  --push-source        Push this folder's source to GitHub as a new commit, without a release.
  --audit-zip          Pack the source for a reviewer (no keys, no build output).
  --create-keys        Create the signing keys. Once, before the first signed build.
  --show-keys          Show the signing keys' fingerprints and where they are kept.
  --backup-keys[=DIR]  Copy all signing keys (~/.keys) to DIR/.keys and check the copy.
  --flathub-manifest   Write the Flathub submission for the published version.
  --clean              Delete all build output. The toolchain and the keys stay.

What --release, --publish and --prerelease build:

  --target=apk         The Android APK (the default). --apk for short.
  --target=flatpak     The Linux Flatpak, as a signed repository and a .flatpak bundle.
  --target=both        Both, with the same version, in one release.

The version is asked first, before anything is set up or built, by --release, --publish,
--prerelease, --debug, --play-bundle and --set-version. The newest release on GitHub is looked
up and the suggestion is the one after it (0.1.3 on GitHub suggests 0.1.4), or this folder's
version if that is higher already. A version that isn't higher than GitHub's is refused.

  --version=X.Y.Z      Answer the version question in advance (also: --version X.Y.Z).

The JDK, Android SDK and NDK, Rust and cargo-ndk are installed into ~/.niix-toolchain
(NIIX_TOOLCHAIN_DIR), without root. System libraries, protoc, cmake, flatpak and the GitHub
CLI come from your distribution; missing ones are listed and installed with sudo if you agree.

Signing keys live in ~/.keys (KEYS_HOME): ~/.keys/android and ~/.keys/niix-rs.

Environment:
  NIIX_REPO=owner/name   GitHub repository to publish to (remembered in ~/.config/niix-rs)
  NIIX_NOTES="..."       one-line release notes (asked when publishing)
  NIIX_VERSION=1.2.3     the same as --version=1.2.3
USAGE
}

# ---- What to do ---------------------------------------------------------------------------------

MODE=""
TARGET=""
PUBLISH=0
PRERELEASE=0
BACKUP_DIR="${NIIX_BACKUP_DIR:-}"
VERSION_OVERRIDE="${NIIX_VERSION:-}"
VERSION_FLAG=0
VERSION=""
REPO=""

set_mode() {
  [ -z "$MODE" ] || [ "$MODE" = "$1" ] || die "Pick one action at a time ($MODE and $1 were both given)."
  MODE="$1"
}

show_menu() {
  local choice
  ask "$(printf '%s\n' \
    'What would you like to do?' \
    '  1) Build the signed release APK (asks for the version)' \
    '  2) Build and publish the release APK to GitHub Releases (asks for the version)' \
    '  3) Build and publish a pre-release APK (asks for the version; offered only with "Include pre-releases" on)' \
    '  4) Build the debug APK (no signing key needed; asks for the version)' \
    '  5) Install the built APK on a connected phone (shows the real error if it fails)' \
    '  6) Run tests on a connected phone (installs the debug APK and watches it for 30 seconds)' \
    '  7) Run the test suite (formatting, lints and every test)' \
    '  8) Build and start the Linux app' \
    '  9) Build the Linux Flatpak (asks for the version)' \
    ' 10) Build both, the release APK and the Linux Flatpak (asks for the version)' \
    ' 11) Build both and publish them on one GitHub release (asks for the version)' \
    ' 12) Build the Google Play bundle (.aab, no self-updater; asks for the version)' \
    ' 13) Push source to GitHub (no release)' \
    ' 14) Set the version for the next release' \
    ' 15) Package a source archive for a reviewer (no keys)' \
    ' 16) Write the Flathub submission for the published version' \
    ' 17) Create signing keys (once, before your first signed build)' \
    ' 18) Show the signing keys' \
    ' 19) Back up all signing keys (~/.keys)' \
    ' 20) Delete all build output' \
    ' 21) Set up everything needed, and nothing else' \
    'Enter a number [1-21]: ')" choice
  apply_choice "$choice"
}

apply_choice() {
  case "$1" in
    1) set_mode release; TARGET=apk ;;
    2) set_mode release; TARGET=apk; PUBLISH=1 ;;
    3) set_mode release; TARGET=apk; PUBLISH=1; PRERELEASE=1 ;;
    4) set_mode debug ;;
    5) set_mode install ;;
    6) set_mode devicetests ;;
    7) set_mode "test" ;;
    8) set_mode run ;;
    9) set_mode release; TARGET=flatpak ;;
    10) set_mode release; TARGET=both ;;
    11) set_mode release; TARGET=both; PUBLISH=1 ;;
    12) set_mode playbundle ;;
    13) set_mode pushsource ;;
    14) set_mode setversion ;;
    15) set_mode auditzip ;;
    16) set_mode flathub ;;
    17) set_mode createkeys ;;
    18) set_mode showkeys ;;
    19) set_mode backupkeys ;;
    20) set_mode clean ;;
    21) set_mode setup ;;
    *) die "'$1' isn't one of the options above." ;;
  esac
}

if [ $# -eq 0 ]; then
  show_menu
else
  while [ $# -gt 0 ]; do
    arg="$1"
    shift
    case "$arg" in
      --setup) set_mode setup ;;
      --release) set_mode release ;;
      --publish) set_mode release; PUBLISH=1 ;;
      --prerelease) set_mode release; PUBLISH=1; PRERELEASE=1 ;;
      --debug) set_mode debug ;;
      --install) set_mode install ;;
      --device-tests) set_mode devicetests ;;
      --test) set_mode "test" ;;
      --run) set_mode run ;;
      --play-bundle) set_mode playbundle ;;
      --push-source) set_mode pushsource ;;
      --set-version) set_mode setversion ;;
      --audit-zip) set_mode auditzip ;;
      --create-keys) set_mode createkeys ;;
      --show-keys) set_mode showkeys ;;
      --backup-keys) set_mode backupkeys ;;
      --backup-keys=*) set_mode backupkeys; BACKUP_DIR="${arg#--backup-keys=}" ;;
      --flathub-manifest) set_mode flathub ;;
      --clean) set_mode clean ;;
      --target=*) TARGET="${arg#--target=}" ;;
      --apk) TARGET=apk ;;
      --flatpak) TARGET=flatpak ;;
      --both) TARGET=both ;;
      --version=*) VERSION_OVERRIDE="${arg#--version=}"; VERSION_FLAG=1 ;;
      --version)
        [ $# -gt 0 ] || die "--version needs a version after it, like --version=1.2.3"
        VERSION_OVERRIDE="$1"
        VERSION_FLAG=1
        shift
        ;;
      -h|--help) usage; exit 0 ;;
      *) die "Unknown argument: $arg (see --help)" ;;
    esac
  done
fi
[ -n "$MODE" ] || die "Nothing to do: give an option (see --help), or run without any for the menu."
case "${TARGET:-apk}" in
  apk|flatpak|both) ;;
  *) die "--target must be apk, flatpak or both (got '$TARGET')." ;;
esac
if [ -n "$TARGET" ] && [ "$MODE" != release ]; then
  die "--target works with --release, --publish and --prerelease."
fi
TARGET="${TARGET:-apk}"
if [ "$PRERELEASE" = 1 ] && [ "$TARGET" != apk ]; then
  die "Pre-releases are for the Android app: the Flatpak always follows the latest release."
fi
asks_version() {
  case "$MODE" in
    release | debug | playbundle | setversion) return 0 ;;
  esac
  return 1
}
if [ "$VERSION_FLAG" = 1 ] && ! asks_version; then
  die "--version goes with --release, --publish, --prerelease, --debug, --play-bundle or --set-version."
fi
target_has_apk() { [ "$TARGET" = apk ] || [ "$TARGET" = both ]; }
target_has_flatpak() { [ "$TARGET" = flatpak ] || [ "$TARGET" = both ]; }

# ---- Packages from the distribution -------------------------------------------------------------

DISTRO=""
if [ -r /etc/os-release ]; then
  # shellcheck disable=SC1091
  DISTRO_IDS="$(. /etc/os-release; printf '%s %s' "${ID:-}" "${ID_LIKE:-}")"
  case " $DISTRO_IDS " in
    *" arch "*|*" archlinux "*|*" manjaro "*|*" endeavouros "*) DISTRO=arch ;;
    *" debian "*|*" ubuntu "*) DISTRO=debian ;;
    *" fedora "*|*" rhel "*) DISTRO=fedora ;;
    *" suse "*|*" opensuse "*|*" opensuse-tumbleweed "*) DISTRO=suse ;;
  esac
fi

packages_for() {
  case "$DISTRO:$1" in
    arch:base) echo base-devel git curl unzip tar perl cmake protobuf pkgconf ;;
    arch:linux) echo gtk4 libadwaita gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugin-pipewire ;;
    arch:flatpak) echo flatpak flatpak-builder python ;;
    arch:publish) echo github-cli gnupg git ;;
    debian:base) echo build-essential git curl ca-certificates unzip tar perl cmake protobuf-compiler pkg-config ;;
    debian:linux) echo libgtk-4-dev libadwaita-1-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
      gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-pipewire \
      libgtk-4-media-gstreamer ;;
    debian:flatpak) echo flatpak flatpak-builder python3 python3-venv ;;
    debian:publish) echo gnupg git ;;
    fedora:base) echo gcc gcc-c++ make git curl unzip tar perl cmake protobuf-compiler pkgconf-pkg-config ;;
    fedora:linux) echo gtk4-devel libadwaita-devel gstreamer1-devel gstreamer1-plugins-base-devel \
      gstreamer1-plugins-base gstreamer1-plugins-good gstreamer1-plugins-bad-free pipewire-gstreamer ;;
    fedora:flatpak) echo flatpak flatpak-builder python3 ;;
    fedora:publish) echo gh gnupg2 git ;;
    suse:base) echo gcc gcc-c++ make git curl unzip tar perl cmake protobuf-devel pkgconf ;;
    suse:linux) echo gtk4-devel libadwaita-devel gstreamer-devel gstreamer-plugins-base-devel \
      gstreamer-plugins-base gstreamer-plugins-good gstreamer-plugins-bad gstreamer-plugin-pipewire ;;
    suse:flatpak) echo flatpak flatpak-builder python3 ;;
    suse:publish) echo gh gpg2 git ;;
  esac
}

package_missing() {
  case "$DISTRO" in
    arch) [ -n "$(pacman -T "$1" 2>/dev/null)" ] ;;
    debian) ! dpkg-query -W -f='${Status}' "$1" 2>/dev/null | grep -q "install ok installed" ;;
    fedora|suse) ! rpm -q --whatprovides "$1" >/dev/null 2>&1 ;;
    *) return 1 ;;
  esac
}

need_packages() {
  local group package missing=()
  if [ -z "$DISTRO" ]; then
    return 0
  fi
  for group in "$@"; do
    for package in $(packages_for "$group"); do
      package_missing "$package" && missing+=("$package")
    done
  done
  [ ${#missing[@]} -gt 0 ] || return 0
  say "These packages are needed and not installed: ${missing[*]}"
  if ! ask_yes "Install them now with sudo?"; then
    die "They are needed. Install them, then run this again."
  fi
  command -v sudo >/dev/null 2>&1 || die "sudo is not installed. Install the packages above as root, then run this again."
  case "$DISTRO" in
    arch)
      if ! on_tty sudo pacman -S --needed --noconfirm "${missing[@]}"; then
        die "pacman could not install them. If it couldn't find a package, update the system first" \
            "(sudo pacman -Syu), then run this again."
      fi
      ;;
    debian)
      on_tty sudo apt-get update || die "apt-get update failed."
      on_tty sudo apt-get install -y "${missing[@]}" || die "apt-get could not install them."
      ;;
    fedora) on_tty sudo dnf install -y "${missing[@]}" || die "dnf could not install them." ;;
    suse) on_tty sudo zypper --non-interactive install "${missing[@]}" || die "zypper could not install them." ;;
  esac
  say "Installed: ${missing[*]}"
}

need_commands() {
  local command missing=()
  for command in "$@"; do
    command -v "$command" >/dev/null 2>&1 || missing+=("$command")
  done
  [ ${#missing[@]} -eq 0 ] || die "Not installed: ${missing[*]}. Install them with your package manager, then run this again."
}

need_base() {
  need_packages base
  need_commands cc make perl cmake protoc pkg-config git curl unzip tar
}

need_linux() {
  need_packages base linux
  need_commands cc make perl cmake protoc pkg-config
  pkg-config --exists gtk4 libadwaita-1 gstreamer-1.0 gstreamer-app-1.0 ||
    die "GTK 4, libadwaita or GStreamer's development files are missing." \
        "Install them with your package manager (see README.md), then run this again."
}

# ---- Downloads ----------------------------------------------------------------------------------

case "$(uname -m)" in
  x86_64|amd64) ARCH=x64; RUST_TRIPLE=x86_64-unknown-linux-gnu; GH_ARCH=amd64 ;;
  aarch64|arm64) ARCH=aarch64; RUST_TRIPLE=aarch64-unknown-linux-gnu; GH_ARCH=arm64 ;;
  *) ARCH=""; RUST_TRIPLE=""; GH_ARCH="" ;;
esac
[ "$(uname -s)" = Linux ] || die "This builds on Linux only."

check_sum() {
  local file="$1" kind="$2" expected="$3" label="$4" actual
  [ -n "$expected" ] || { rm -f "$file"; die "No checksum was published for $label, so it was not used."; }
  case "$kind" in
    sha256) actual="$(ak_sha256 "$file")" ;;
    sha1) actual="$(sha1sum "$file" | cut -d' ' -f1)" ;;
  esac
  if [ "$actual" != "$expected" ]; then
    rm -f "$file"
    die "$label does not match its published checksum. It was deleted, and nothing was installed." \
        "expected: $expected" "actual:   $actual"
  fi
  say "$label: checksum verified."
}

download() {
  curl -fL --retry 3 --retry-delay 2 --proto '=https' --tlsv1.2 -sS -o "$2" "$1" ||
    die "Could not download $1"
}

# ---- Rust ---------------------------------------------------------------------------------------

RUST_CHANNEL="$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)"

ensure_rust() {
  [ -n "$RUST_CHANNEL" ] || die "rust-toolchain.toml has no channel."
  if [ -x "$TOOLCHAIN/rust/cargo/bin/rustup" ]; then
    export RUSTUP_HOME="$TOOLCHAIN/rust/rustup" CARGO_HOME="$TOOLCHAIN/rust/cargo"
    export PATH="$CARGO_HOME/bin:$PATH"
  elif command -v rustup >/dev/null 2>&1; then
    export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
  else
    [ -n "$RUST_TRIPLE" ] || die "Rust can't be set up automatically on $(uname -m). Install rustup, then run this again."
    say "Setting up Rust in $TOOLCHAIN/rust"
    local dir="$TOOLCHAIN/rust" url="https://static.rust-lang.org/rustup/dist/$RUST_TRIPLE/rustup-init"
    mkdir -p "$dir"
    download "$url" "$dir/rustup-init"
    download "$url.sha256" "$dir/rustup-init.sha256"
    check_sum "$dir/rustup-init" sha256 "$(cut -d' ' -f1 < "$dir/rustup-init.sha256")" "rustup"
    chmod +x "$dir/rustup-init"
    export RUSTUP_HOME="$dir/rustup" CARGO_HOME="$dir/cargo"
    "$dir/rustup-init" -y --no-modify-path --profile minimal --default-toolchain none >/dev/null ||
      die "rustup could not be set up."
    rm -f "$dir/rustup-init" "$dir/rustup-init.sha256"
    export PATH="$CARGO_HOME/bin:$PATH"
  fi
  if ! rustup run "$RUST_CHANNEL" rustc --version >/dev/null 2>&1; then
    say "Installing Rust $RUST_CHANNEL"
    rustup toolchain install "$RUST_CHANNEL" --profile minimal --component rustfmt,clippy ||
      die "Rust $RUST_CHANNEL could not be installed."
  fi
  rustup component add --toolchain "$RUST_CHANNEL" rustfmt clippy >/dev/null 2>&1 || true
  export RUSTUP_TOOLCHAIN="$RUST_CHANNEL"
  say "Rust: $(rustc --version)"
}

ensure_android_rust() {
  ensure_rust
  rustup target add --toolchain "$RUST_CHANNEL" aarch64-linux-android armv7-linux-androideabi >/dev/null ||
    die "The Android targets for Rust could not be installed."
  if ! command -v cargo-ndk >/dev/null 2>&1; then
    say "Installing cargo-ndk"
    env -u RUSTUP_TOOLCHAIN cargo install --locked cargo-ndk || die "cargo-ndk could not be installed."
  fi
}

# ---- Java ---------------------------------------------------------------------------------------

JDK_FEATURE=21

java_major() {
  "$1" -version 2>&1 | grep -m1 -oE 'version "[0-9]+' | grep -oE '[0-9]+$' || true
}

ensure_jdk() {
  local candidate major
  for candidate in "${JAVA_HOME:-}" "$TOOLCHAIN/jdk$JDK_FEATURE" "$TOOLCHAIN/jdk"; do
    [ -n "$candidate" ] && [ -x "$candidate/bin/java" ] && [ -x "$candidate/bin/keytool" ] || continue
    major="$(java_major "$candidate/bin/java")"
    if [ -n "$major" ] && [ "$major" -ge 17 ] && [ "$major" -le 24 ]; then
      export JAVA_HOME="$candidate" PATH="$candidate/bin:$PATH"
      return 0
    fi
  done
  [ -n "$ARCH" ] || die "A JDK can't be set up automatically on $(uname -m). Install JDK 21 and set JAVA_HOME."
  say "Setting up Java $JDK_FEATURE (Eclipse Temurin) in $TOOLCHAIN/jdk$JDK_FEATURE"
  local archive="$TOOLCHAIN/jdk.tar.gz" sums="$TOOLCHAIN/jdk.sha256" url expected
  url="$(curl -f --retry 3 --proto '=https' --tlsv1.2 -sS -o /dev/null -w '%{redirect_url}' \
    "https://api.adoptium.net/v3/binary/latest/$JDK_FEATURE/ga/linux/$ARCH/jdk/hotspot/normal/eclipse")" ||
    die "Could not find the JDK download."
  url="${url%%\?*}"
  [[ "$url" =~ ^https://github\.com/adoptium/[A-Za-z0-9._-]+/releases/download/[A-Za-z0-9._%+-]+/[A-Za-z0-9._-]+\.tar\.gz$ ]] ||
    die "The JDK download address is not the one expected: ${url:-none}"
  download "$url" "$archive"
  download "$url.sha256.txt" "$sums"
  expected="$(head -c 64 "$sums" | tr -d '\0')"
  [[ "$expected" =~ ^[0-9a-f]{64}$ ]] || { rm -f "$archive" "$sums"; die "The JDK's published checksum could not be read. Nothing was installed."; }
  check_sum "$archive" sha256 "$expected" "JDK"
  rm -rf "$TOOLCHAIN/jdk$JDK_FEATURE"
  mkdir -p "$TOOLCHAIN/jdk$JDK_FEATURE"
  tar -xzf "$archive" -C "$TOOLCHAIN/jdk$JDK_FEATURE" --strip-components=1
  rm -f "$archive" "$sums"
  export JAVA_HOME="$TOOLCHAIN/jdk$JDK_FEATURE" PATH="$TOOLCHAIN/jdk$JDK_FEATURE/bin:$PATH"
  say "Java: $(java_major "$JAVA_HOME/bin/java")"
}

# ---- Android SDK and NDK ------------------------------------------------------------------------

SDK_PLATFORM="android-36"
SDK=""
SDKMANAGER=""

find_sdkmanager() {
  local candidate revision best="" best_revision=""
  SDKMANAGER=""
  for candidate in "$SDK"/cmdline-tools/*/bin/sdkmanager; do
    [ -x "$candidate" ] || continue
    revision="$(sed -n '/^Pkg.Revision=/{s/^Pkg.Revision=//p;q}' "${candidate%/bin/sdkmanager}/source.properties" 2>/dev/null)"
    revision="${revision:-0}"
    if [ -z "$best" ] || [ "$(printf '%s\n%s\n' "$best_revision" "$revision" | sort -V | tail -n 1)" = "$revision" ]; then
      best="$candidate"
      best_revision="$revision"
    fi
  done
  [ -n "$best" ] || return 1
  SDKMANAGER="$best"
}

bootstrap_cmdline_tools() {
  local list="$TOOLCHAIN/repository2-3.xml" name sha zip="$TOOLCHAIN/cmdline-tools.zip"
  say "Setting up the Android SDK in $SDK"
  download "https://dl.google.com/android/repository/repository2-3.xml" "$list"
  name="$(grep -oE 'commandlinetools-linux-[0-9]+_latest\.zip' "$list" | sort -t- -k3 -n | tail -n 1 || true)"
  [ -n "$name" ] || die "Google's list of SDK packages has no command-line tools for Linux."
  sha="$(awk -v name="$name" '
      /<archive>/ { block = "" }
      { block = block $0 "\n" }
      /<\/archive>/ && index(block, "<url>" name "</url>") {
        if (match(block, /<checksum[^>]*>[0-9a-f]+<\/checksum>/)) {
          value = substr(block, RSTART, RLENGTH); sub(/<checksum[^>]*>/, "", value); sub(/<\/checksum>/, "", value)
          print value; exit
        }
      }' "$list")"
  download "https://dl.google.com/android/repository/$name" "$zip"
  check_sum "$zip" sha1 "$sha" "Android command-line tools"
  rm -rf "$SDK/cmdline-tools/latest" "$SDK/cmdline-tools/cmdline-tools"
  mkdir -p "$SDK/cmdline-tools"
  unzip -q "$zip" -d "$SDK/cmdline-tools"
  mv "$SDK/cmdline-tools/cmdline-tools" "$SDK/cmdline-tools/latest"
  rm -f "$zip" "$list"
  find_sdkmanager || die "The command-line tools did not unpack as expected."
}

sdk_install() {
  local status=0
  set +o pipefail
  yes 2>/dev/null | "$SDKMANAGER" --sdk_root="$SDK" "$@" >/dev/null || status=$?
  set -o pipefail
  [ "$status" -eq 0 ] || die "sdkmanager could not install: $*"
}

SDK_CATALOG=""

sdk_catalog() {
  [ -z "$SDK_CATALOG" ] || return 0
  local list="$TOOLCHAIN/repository2-3.xml" table="$TOOLCHAIN/sdk-packages.tsv"
  download "https://dl.google.com/android/repository/repository2-3.xml" "$list"
  sed 's/</\n</g' "$list" | awk '
    function text(line) { sub(/^[^>]*>/, "", line); gsub(/[ \t\r]/, "", line); return line }
    BEGIN { stable = "channel-0" }
    /^<channel id="[^"]*">[ \t\r]*stable/ { stable = $0; sub(/^<channel id="/, "", stable); sub(/".*/, "", stable) }
    /^<remotePackage / {
      path = ""; channel = ""; url = ""; sum = ""
      if (match($0, /path="[^"]*"/)) path = substr($0, RSTART + 6, RLENGTH - 7)
    }
    /^<channelRef / { if (match($0, /ref="[^"]*"/)) channel = substr($0, RSTART + 5, RLENGTH - 6) }
    /^<archive>/ { a_url = ""; a_sum = ""; a_os = ""; a_arch = "" }
    /^<checksum/ { a_sum = text($0) }
    /^<url>/ { a_url = text($0) }
    /^<host-os>/ { a_os = text($0) }
    /^<host-arch>/ { a_arch = text($0) }
    /^<\/archive>/ {
      if ((a_os == "" || a_os == "linux") && (a_arch == "" || a_arch == "x64" || a_arch == "x86_64") && url == "") {
        url = a_url; sum = a_sum
      }
    }
    /^<\/remotePackage>/ {
      if (path != "" && channel == stable && url != "" && sum != "") print path "\t" url "\t" sum
      path = ""
    }' > "$table"
  rm -f "$list"
  [ -s "$table" ] || die "Google's list of SDK packages could not be read. Check the connection, then run this again."
  SDK_CATALOG="$table"
}

sdk_newest() {
  awk -F'\t' -v pattern="$1" '$1 ~ pattern { print $1 }' "$SDK_CATALOG" | sort -uV | tail -n 1
}

sdk_has() {
  [ -f "$SDK/${1//;//}/source.properties" ]
}

sdk_add() {
  local package="$1" dest="$SDK/${1//;//}" errors="$TOOLCHAIN/sdkmanager.log" url sum kind zip stage top
  sdk_has "$package" && return 0
  say "Installing into the Android SDK: $package"
  if [ -n "$SDKMANAGER" ]; then
    set +o pipefail
    yes 2>/dev/null | "$SDKMANAGER" --sdk_root="$SDK" "$package" >/dev/null 2>"$errors" || true
    set -o pipefail
    sdk_has "$package" && return 0
  fi
  sdk_catalog
  url="$(awk -F'\t' -v p="$package" '$1 == p { print $2; exit }' "$SDK_CATALOG")"
  sum="$(awk -F'\t' -v p="$package" '$1 == p { print $3; exit }' "$SDK_CATALOG")"
  [ -n "$url" ] || die "Google's list of SDK packages has no $package for Linux."
  case "${#sum}" in
    40) kind=sha1 ;;
    64) kind=sha256 ;;
    *) die "Google's list of SDK packages has no usable checksum for $package." ;;
  esac
  [[ "$url" =~ ^[A-Za-z0-9._/-]+\.zip$ ]] && [[ "$url" != *..* ]] ||
    die "The download address of $package is not the one expected: $url"
  [[ "$sum" =~ ^[0-9a-f]+$ ]] || die "Google's list of SDK packages has no usable checksum for $package."
  say "Downloading $package from Google directly (sdkmanager did not install it)"
  zip="$TOOLCHAIN/sdk-package.zip"
  stage="$SDK/.niix-unpack"
  download "https://dl.google.com/android/repository/$url" "$zip"
  check_sum "$zip" "$kind" "$sum" "$package"
  rm -rf "$stage" "$dest"
  mkdir -p "$stage" "$(dirname "$dest")"
  unzip -q "$zip" -d "$stage" || { rm -rf "$stage" "$zip"; die "$package could not be unpacked."; }
  rm -f "$zip"
  top="$(find "$stage" -mindepth 1 -maxdepth 1)"
  if [ "$(printf '%s\n' "$top" | wc -l)" = 1 ] && [ -d "$top" ]; then
    mv "$top" "$dest"
    rm -rf "$stage"
  else
    mv "$stage" "$dest"
  fi
  sdk_has "$package" || die "$package did not unpack as expected (no source.properties in $dest)."
}

ensure_android_sdk() {
  ensure_jdk
  local candidate
  SDK=""
  for candidate in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}" \
      "$(sed -n 's/^sdk.dir=//p' android/local.properties 2>/dev/null)" \
      "$TOOLCHAIN/android-sdk" "$HOME/Android/Sdk"; do
    if [ -n "$candidate" ] && [ -d "$candidate" ]; then SDK="$candidate"; break; fi
  done
  SDK="${SDK:-$TOOLCHAIN/android-sdk}"
  mkdir -p "$SDK"
  find_sdkmanager || bootstrap_cmdline_tools

  set +o pipefail
  yes 2>/dev/null | "$SDKMANAGER" --sdk_root="$SDK" --licenses >/dev/null 2>&1 || true
  set -o pipefail

  local marker="$SDK/.niix-cmdline-tools-checked"
  if [ ! -f "$marker" ] || [ -n "$(find "$marker" -mtime +30 2>/dev/null)" ]; then
    if "$SDKMANAGER" --sdk_root="$SDK" --list 2>&1 | grep -q "only understands SDK XML versions"; then
      say "Updating the Android command-line tools"
      sdk_install "cmdline-tools;latest"
      find_sdkmanager || die "The updated command-line tools can't be found."
    fi
    touch "$marker"
  fi

  local build_tools ndk
  sdk_has "platform-tools" && sdk_has "platforms;$SDK_PLATFORM" &&
    ls "$SDK"/build-tools/36.*/source.properties >/dev/null 2>&1 &&
    ls "$SDK"/ndk/[0-9]*/source.properties >/dev/null 2>&1 || sdk_catalog
  sdk_add "platform-tools"
  sdk_add "platforms;$SDK_PLATFORM"
  if ! ls "$SDK"/build-tools/36.*/source.properties >/dev/null 2>&1; then
    build_tools="$(sdk_newest '^build-tools;36[.][0-9.]+$')"
    [ -n "$build_tools" ] || die "Google's list of SDK packages has no build-tools 36."
    sdk_add "$build_tools"
  fi
  if ! ls "$SDK"/ndk/[0-9]*/source.properties >/dev/null 2>&1; then
    ndk="$(sdk_newest '^ndk;[0-9.]+$')"
    [ -n "$ndk" ] || die "Google's list of SDK packages has no NDK."
    sdk_add "$ndk"
  fi

  export ANDROID_HOME="$SDK" ANDROID_SDK_ROOT="$SDK"
  ANDROID_NDK_HOME="$(ls "$SDK"/ndk/[0-9]*/source.properties 2>/dev/null | sort -V | tail -n 1 || true)"
  ANDROID_NDK_HOME="${ANDROID_NDK_HOME%/source.properties}"
  [ -n "$ANDROID_NDK_HOME" ] || die "No NDK is installed in $SDK."
  export ANDROID_NDK_HOME
  local tools
  tools="$(ls "$SDK"/build-tools/[0-9]*/source.properties 2>/dev/null | sort -V | tail -n 1 || true)"
  tools="${tools%/source.properties}"
  [ -n "$tools" ] || die "No build-tools are installed in $SDK."
  export PATH="$SDK/platform-tools:$tools:$PATH"
  printf 'sdk.dir=%s\n' "$SDK" > android/local.properties
  say "Android SDK: $SDK (NDK $(basename "$ANDROID_NDK_HOME"))"
}

readonly WRAPPER_SHA256="7d3a4ac4de1c32b59bc6a4eb8ecb8e612ccd0cf1ae1e99f66902da64df296172"
check_wrapper() {
  local actual
  actual="$(ak_sha256 android/gradle/wrapper/gradle-wrapper.jar)"
  [ "$actual" = "$WRAPPER_SHA256" ] ||
    die "android/gradle/wrapper/gradle-wrapper.jar is not the one Gradle published; it was not run." \
        "expected: $WRAPPER_SHA256" "actual:   $actual"
  chmod +x android/gradlew
}

ensure_android() {
  need_base
  ensure_android_sdk
  ensure_android_rust
  check_wrapper
}

# ---- GitHub CLI and Flatpak tools ---------------------------------------------------------------

ensure_gh() {
  need_packages publish
  if ! command -v gh >/dev/null 2>&1 && [ -x "$TOOLCHAIN/gh/bin/gh" ]; then
    export PATH="$TOOLCHAIN/gh/bin:$PATH"
  fi
  if ! command -v gh >/dev/null 2>&1; then
    [ -n "$GH_ARCH" ] || die "The GitHub CLI can't be set up automatically on $(uname -m). Install gh."
    say "Setting up the GitHub CLI in $TOOLCHAIN/gh"
    local tag version base archive="$TOOLCHAIN/gh.tar.gz" sums="$TOOLCHAIN/gh.sums"
    tag="$(curl -fsSL --proto '=https' https://api.github.com/repos/cli/cli/releases/latest |
      grep -m1 -oE '"tag_name": *"v[0-9.]+"' | grep -oE 'v[0-9.]+')" || die "Could not find the GitHub CLI's latest version."
    version="${tag#v}"
    base="https://github.com/cli/cli/releases/download/$tag"
    download "$base/gh_${version}_linux_${GH_ARCH}.tar.gz" "$archive"
    download "$base/gh_${version}_checksums.txt" "$sums"
    check_sum "$archive" sha256 "$(grep " gh_${version}_linux_${GH_ARCH}.tar.gz\$" "$sums" | cut -d' ' -f1)" "GitHub CLI"
    rm -rf "$TOOLCHAIN/gh"
    mkdir -p "$TOOLCHAIN/gh"
    tar -xzf "$archive" -C "$TOOLCHAIN/gh" --strip-components=1
    rm -f "$archive" "$sums"
    export PATH="$TOOLCHAIN/gh/bin:$PATH"
  fi
  if ! gh auth status >/dev/null 2>&1; then
    say "Signing the GitHub CLI in to GitHub (once)"
    on_tty gh auth login --hostname github.com --git-protocol https --web || die "gh could not sign in."
  fi
  gh auth setup-git >/dev/null 2>&1 || true
}

ensure_flatpak_tools() {
  need_packages base linux flatpak
  need_commands flatpak flatpak-builder
  flatpak --user remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo ||
    die "Could not add Flathub."
}

# ---- Keys ---------------------------------------------------------------------------------------

RS_KEYS="$KEYS_HOME/niix-rs"
OLD_KEYS="$(head -n 1 "$HOME/.config/niix/key-dir" 2>/dev/null || true)"
OLD_KEYS="${NIIX_KEY_DIR:-${OLD_KEYS:-$KEYS_HOME/niix}}"
if [ -f "$OLD_KEYS/update-signing-key.pem" ]; then
  UPDATE_KEY_FILE="$OLD_KEYS/update-signing-key.pem"
else
  UPDATE_KEY_FILE="$RS_KEYS/update.key"
fi
STANDBY_KEY_FILE="$RS_KEYS/standby.key"
STANDBY_PUB_FILE="$RS_KEYS/standby.pub"
if [ -f "$OLD_KEYS/keystore-play.properties" ]; then
  PLAY_PROPS="$OLD_KEYS/keystore-play.properties"
else
  PLAY_PROPS="$RS_KEYS/keystore-play.properties"
fi
GPG_HOME="$RS_KEYS/gnupg"
GPG_ID_FILE="$RS_KEYS/gpg-key-id"

EXPOSED_UPDATE_KEY="9a6e9d9d475afb2945e5bb8afab19062058e131e4caafc44a76a41967973d4d8"
EXPOSED_APK_CERT="055ac0d3b49f020a1555d66d5c373ba9094f8966c9f8ff4b260847e8de8a3b30"

public_key_base64() {
  local key="$1"
  if [[ "$key" =~ ^[0-9a-fA-F]{64}$ ]]; then
    # shellcheck disable=SC2059
    printf "$(printf '%s' "$key" | sed 's/../\\x&/g')" | base64 -w0
  else
    printf '%s' "$key"
  fi
}

public_key_hex() {
  printf '%s' "$1" | base64 -d 2>/dev/null | od -An -tx1 | tr -d ' \n'
}

play_value() {
  ak_value "$PLAY_PROPS" "$1"
}

use_keytool() {
  ensure_jdk
  AK_KEYTOOL="$JAVA_HOME/bin/keytool"
  export AK_KEYTOOL
}

niix_release() {
  cargo run -q --release -p niix-release -- "$@"
}

standby_public() {
  if [ -n "${NIIX_UPDATE_STANDBY:-}" ]; then
    public_key_base64 "$NIIX_UPDATE_STANDBY"
  elif [ -f "$STANDBY_PUB_FILE" ]; then
    head -n 1 "$STANDBY_PUB_FILE"
  fi
}

play_complete() {
  [ -f "$PLAY_PROPS" ] && [ -f "$(play_value storeFile)" ] && [ -n "$(play_value storePassword)" ]
}

keys_complete() {
  ak_shared_exists && [ -f "$UPDATE_KEY_FILE" ] && [ -n "$(standby_public)" ] && play_complete &&
    [ -f "$GPG_ID_FILE" ]
}

check_not_exposed() {
  local public
  if [ -f "$UPDATE_KEY_FILE" ]; then
    public="$(niix_release public-key "$UPDATE_KEY_FILE")" || die "$UPDATE_KEY_FILE can't be read as an update key."
    [ "$(public_key_hex "$public")" != "$EXPOSED_UPDATE_KEY" ] ||
      die "$UPDATE_KEY_FILE is the update key that was exposed. Nothing was signed with it." \
          "Move it away, then make a new one with option 17."
  fi
  if target_has_apk && ak_shared_exists; then
    local digest
    use_keytool
    digest="$(ak_shared_digest)" ||
      die "Could not read the certificate of $AK_SHARED_KS." "Check the password in $AK_SHARED_ENV."
    [ -n "$digest" ] ||
      die "Could not read the certificate of $AK_SHARED_KS." "Check the password in $AK_SHARED_ENV."
    [ "$digest" != "$EXPOSED_APK_CERT" ] ||
      die "$AK_SHARED_KS is the APK key that was exposed. Nothing was signed with it."
  fi
}

create_keys() {
  need_base
  ensure_rust
  use_keytool
  need_packages publish
  need_commands gpg
  ak_secure || die "Could not prepare $KEYS_HOME."
  mkdir -p "$RS_KEYS"
  chmod 700 "$RS_KEYS"
  local made=()

  if ! ak_shared_exists; then
    ak_create_shared || die "The shared Android key could not be made."
    made+=("the Android key all apps share ($AK_SHARED_DIR)")
  fi
  if [ ! -f "$UPDATE_KEY_FILE" ]; then
    ( umask 077; niix_release keygen "$UPDATE_KEY_FILE" >/dev/null ) || die "The update key could not be made."
    made+=("the update key ($UPDATE_KEY_FILE)")
  fi
  if [ -z "$(standby_public)" ]; then
    if [ ! -f "$STANDBY_KEY_FILE" ]; then
      ( umask 077; niix_release keygen "$STANDBY_KEY_FILE" >/dev/null ) || die "The standby key could not be made."
    fi
    ( umask 077; niix_release public-key "$STANDBY_KEY_FILE" > "$STANDBY_PUB_FILE" ) ||
      die "The standby key's public half could not be written."
    made+=("the standby update key ($STANDBY_KEY_FILE)")
  fi
  if ! play_complete; then
    [ ! -e "$PLAY_PROPS" ] ||
      die "$PLAY_PROPS doesn't lead to a usable Google Play upload key. Restore it from your backup."
    local password store="$RS_KEYS/niix-play-upload.jks"
    [ ! -e "$store" ] || die "$store exists without its passwords. Restore them from your backup."
    password="$(ak_random_secret)"
    ( umask 077; AK_NEW_PASSWORD="$password" "$AK_KEYTOOL" -genkeypair -noprompt \
        -keystore "$store" -storetype PKCS12 -storepass:env AK_NEW_PASSWORD -keypass:env AK_NEW_PASSWORD \
        -alias niix-upload -keyalg RSA -keysize 4096 -validity 10000 -dname "CN=NiiX" >/dev/null 2>&1 ) ||
      { rm -f "$store"; die "keytool could not make the Google Play upload key."; }
    ( umask 077; printf 'storeFile=%s\nstorePassword=%s\nkeyAlias=%s\nkeyPassword=%s\n' \
        "$store" "$password" niix-upload "$password" > "$PLAY_PROPS" )
    made+=("the Google Play upload key ($store)")
  fi
  if [ ! -f "$GPG_ID_FILE" ]; then
    mkdir -p "$GPG_HOME"
    chmod 700 "$GPG_HOME"
    GNUPGHOME="$GPG_HOME" gpg --batch --pinentry-mode loopback --passphrase '' \
      --quick-generate-key "NiiX releases" rsa4096 sign never >/dev/null 2>&1 ||
      die "gpg could not make the key that signs the Flatpak repository."
    local fingerprint
    fingerprint="$(GNUPGHOME="$GPG_HOME" gpg --batch --with-colons --list-secret-keys 2>/dev/null |
      awk -F: '/^fpr:/ { print $10; exit }')"
    [ -n "$fingerprint" ] || die "The new GPG key could not be found."
    ( umask 077; printf '%s\n' "$fingerprint" > "$GPG_ID_FILE" )
    made+=("the Flatpak repository key ($GPG_HOME)")
  fi
  ak_secure || true

  if [ ${#made[@]} -eq 0 ]; then
    say "Every key already exists; nothing was changed. (Keys are never replaced.)"
  else
    say "Made:"
    printf '      %s\n' "${made[@]}"
    say "Back them up now (option 19), to two places that are offline. Without them no update can"
    say "ever be signed again; anyone who has them can sign one."
  fi
}

need_keys() {
  keys_complete && return 0
  say "The signing keys aren't all made yet."
  ask_yes "Make the missing ones now, in $KEYS_HOME?" || die "Signed builds need the keys (option 17)."
  create_keys
}

export_keys() {
  local password
  password="$(ak_shared_password)" || die "$AK_SHARED_ENV has no KEYSTORE_PASSWORD."
  NIIX_KEY_ALIAS="$(ak_shared_alias)"
  export NIIX_KEYSTORE="$AK_SHARED_KS" NIIX_KEYSTORE_PASSWORD="$password" NIIX_KEY_ALIAS
  export NIIX_UPDATE_SECRET="$UPDATE_KEY_FILE"
  NIIX_UPDATE_STANDBY="$(standby_public)"
  export NIIX_UPDATE_STANDBY
  check_not_exposed
  export GNUPGHOME="$GPG_HOME"
  NIIX_GPG_KEY="$(head -n 1 "$GPG_ID_FILE")"
  export NIIX_GPG_KEY
}

export_play_key() {
  NIIX_PLAY_KEYSTORE="$(play_value storeFile)" || die "$PLAY_PROPS has no storeFile."
  NIIX_PLAY_KEYSTORE_PASSWORD="$(play_value storePassword)" || die "$PLAY_PROPS has no storePassword."
  NIIX_PLAY_KEY_ALIAS="$(play_value keyAlias)" || die "$PLAY_PROPS has no keyAlias."
  NIIX_PLAY_KEY_PASSWORD="$(play_value keyPassword || printf '%s' "$NIIX_PLAY_KEYSTORE_PASSWORD")"
  [ -f "$NIIX_PLAY_KEYSTORE" ] || die "The Google Play upload key ($NIIX_PLAY_KEYSTORE) is missing. Restore it from your backup."
  export NIIX_PLAY_KEYSTORE NIIX_PLAY_KEYSTORE_PASSWORD NIIX_PLAY_KEY_ALIAS NIIX_PLAY_KEY_PASSWORD
}

show_keys() {
  use_keytool
  say "Keys in $KEYS_HOME (folder only you can open; back it up offline)"
  if ak_shared_exists; then
    printf '  Android (all apps)   %s\n                       SHA-256 %s\n' "$AK_SHARED_KS" "$(ak_shared_digest)"
  else
    printf '  Android (all apps)   not made yet\n'
  fi
  if play_complete; then
    printf '  Google Play upload   %s\n                       SHA-256 %s\n' "$(play_value storeFile)" \
      "$(ak_fingerprint "$(play_value storeFile)" "$(play_value storePassword)" "$(play_value keyAlias)")"
  else
    printf '  Google Play upload   not made yet\n'
  fi
  if [ -f "$UPDATE_KEY_FILE" ]; then
    need_base
    ensure_rust >/dev/null
    printf '  Update key           %s\n                       public %s\n' "$UPDATE_KEY_FILE" "$(niix_release public-key "$UPDATE_KEY_FILE")"
  else
    printf '  Update key           not made yet\n'
  fi
  if [ -n "$(standby_public)" ]; then
    printf '  Standby update key   %s\n                       public %s\n' \
      "$([ -f "$STANDBY_KEY_FILE" ] && [ -z "${NIIX_UPDATE_STANDBY:-}" ] && printf '%s' "$STANDBY_KEY_FILE" || printf '(kept elsewhere)')" "$(standby_public)"
  else
    printf '  Standby update key   not made yet\n'
  fi
  if [ -f "$GPG_ID_FILE" ]; then
    printf '  Flatpak repository   %s\n                       fingerprint %s\n' "$GPG_HOME" "$(head -n 1 "$GPG_ID_FILE")"
  else
    printf '  Flatpak repository   not made yet\n'
  fi
}

backup_keys() {
  local dir="$BACKUP_DIR"
  if [ -z "$dir" ]; then
    ask "Back up to which folder (such as a USB stick)? " dir
  fi
  # shellcheck disable=SC2088
  case "$dir" in
    "~") dir="$HOME" ;;
    "~/"*) dir="$HOME/${dir#\~/}" ;;
  esac
  [ -n "$dir" ] || die "No folder given."
  [ -d "$dir" ] || die "$dir does not exist. Plug the drive in, or make the folder, first."
  ak_backup "$dir" || die "The keys were not backed up."
}

# ---- Version ------------------------------------------------------------------------------------

workspace_crates() {
  local manifest
  for manifest in crates/*/Cargo.toml; do
    grep -qE '^version\.workspace *= *true' "$manifest" || continue
    awk '/^\[package\]/ { inside = 1; next } /^\[/ { inside = 0 }
         inside && /^name *= *"/ { gsub(/.*= *"|".*/, ""); print; exit }' "$manifest"
  done
}

locked_versions() {
  awk -v names=" $1 " '
    /^\[\[package\]\]$/ { if (name != "" && !sourced && index(names, " " name " ")) print version; name = ""; version = ""; sourced = 0; next }
    /^name = "/ { name = $0; gsub(/^name = "|"$/, "", name) }
    /^version = "/ { version = $0; gsub(/^version = "|"$/, "", version) }
    /^source = / { sourced = 1 }
    END { if (name != "" && !sourced && index(names, " " name " ")) print version }' Cargo.lock
}

set_version() {
  local new="$1" names
  names="$(workspace_crates | tr '\n' ' ')"
  [ -n "${names// /}" ] || die "No crate in crates/ takes its version from Cargo.toml."
  [ -f Cargo.lock ] || die "Cargo.lock is missing. Unzip the whole project into an empty folder."
  awk -v new="$new" '/^\[workspace.package\]/ { inside = 1; print; next } /^\[/ { inside = 0 }
       inside && !done && /^version *= *"/ { print "version = \"" new "\""; done = 1; next } { print }' \
    Cargo.toml > Cargo.toml.new
  awk -v new="$new" -v names=" $names" '
    function flush(   i, line) {
      for (i = 1; i <= n; i++) {
        line = buf[i]
        if (member && !sourced && line ~ /^version = "/) line = "version = \"" new "\""
        print line
      }
      n = 0; member = 0; sourced = 0
    }
    /^\[\[package\]\]$/ { flush() }
    { buf[++n] = $0 }
    /^name = "/ { name = $0; gsub(/^name = "|"$/, "", name); if (index(names, " " name " ")) member = 1 }
    /^source = / { sourced = 1 }
    END { flush() }' Cargo.lock > Cargo.lock.new
  mv Cargo.toml.new Cargo.toml
  mv Cargo.lock.new Cargo.lock
  [ "$(current_version)" = "$new" ] || die "Could not set the version in Cargo.toml."
  [ "$(locked_versions "$names" | sort -u)" = "$new" ] || die "Could not set the version in Cargo.lock."
}

github_tag_names() {
  local repo="$1" kind page body code names
  if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
    gh api --paginate "repos/$repo/releases?per_page=100" --jq '.[].tag_name' 2>/dev/null || return 1
    gh api --paginate "repos/$repo/tags?per_page=100" --jq '.[].name' 2>/dev/null || return 1
    return 0
  fi
  command -v curl >/dev/null 2>&1 || return 1
  for kind in releases tags; do
    page=1
    while [ "$page" -le 100 ]; do
      body="$(mktemp)"
      code="$(curl -sS --retry 3 --retry-delay 2 --connect-timeout 10 --max-time 30 --proto '=https' --tlsv1.2 \
        -o "$body" -w '%{http_code}' -H 'Accept: application/vnd.github+json' \
        "https://api.github.com/repos/$repo/$kind?per_page=100&page=$page" 2>/dev/null)" || code=000
      if [ "$code" != 200 ]; then
        rm -f "$body"
        return 1
      fi
      if [ "$kind" = releases ]; then
        names="$(grep -oE '"tag_name": *"[^"]*"' "$body" | sed -E 's/.*"([^"]*)"$/\1/' || true)"
      else
        names="$(grep -oE '"name": *"[^"]*"' "$body" | sed -E 's/.*"([^"]*)"$/\1/' || true)"
      fi
      rm -f "$body"
      [ -n "$names" ] || break
      printf '%s\n' "$names"
      page=$((page + 1))
    done
  done
}

newest_github_version() {
  local repo="$1" names name version number best="" best_number=-1
  names="$(github_tag_names "$repo")" || return 1
  while IFS= read -r name; do
    version="${name#v}"
    valid_version "$version" || continue
    number="$(version_number "$version")"
    if [ "$number" -gt "$best_number" ]; then
      best="$(plain_version "$version")"
      best_number="$number"
    fi
  done <<< "$names"
  printf '%s' "$best"
}

plain_version() {
  local major minor patch
  IFS=. read -r major minor patch <<< "$1"
  printf '%d.%d.%d' "$((10#$major))" "$((10#$minor))" "$((10#$patch))"
}

choose_version() {
  local purpose="$1" current newest="" suggested answer checked=1 shown
  current="$(current_version)"
  valid_version "$current" || die "The version in Cargo.toml ($current) must be like 1.2.3."
  current="$(plain_version "$current")"
  say "Looking up the newest release on github.com/$REPO"
  if newest="$(newest_github_version "$REPO")"; then
    if [ -z "$newest" ]; then
      shown="nothing published yet"
      suggested="$current"
    else
      shown="$newest"
      if [ "$(version_number "$current")" -gt "$(version_number "$newest")" ]; then
        suggested="$current"
      else
        suggested="$(next_version "$newest")"
      fi
    fi
  else
    checked=0
    newest=""
    shown="couldn't be reached"
    case "$purpose" in
      publish)
        warn "Could not look up the releases on github.com/$REPO yet. They are looked up again after"
        warn "signing in to GitHub, and nothing is published unless the version is higher."
        suggested="$(next_version "$current")"
        ;;
      set)
        warn "Could not look up the releases on github.com/$REPO; the version can't be checked against them."
        suggested="$(next_version "$current")"
        ;;
      *)
        warn "Could not look up the releases on github.com/$REPO; the version can't be checked against them."
        suggested="$current"
        ;;
    esac
  fi
  answer="$VERSION_OVERRIDE"
  if [ -z "$answer" ]; then
    ask "Version (GitHub: $shown; this folder: $current) [Enter for $suggested]: " answer
    answer="${answer:-$suggested}"
  fi
  answer="${answer//[[:space:]]/}"
  answer="${answer#v}"
  valid_version "$answer" || die "'$answer' is not a version like 1.2.3 (three numbers with dots, the last two below 100)."
  answer="$(plain_version "$answer")"
  if [ "$checked" = 1 ] && [ -n "$newest" ] &&
    [ "$(version_number "$answer")" -le "$(version_number "$newest")" ]; then
    die "$answer isn't higher than $newest, the newest release on GitHub: apps wouldn't take it as an update." \
      "Choose $(next_version "$newest") or higher."
  fi
  if [ "$(version_number "$answer")" -lt "$(version_number "$current")" ]; then
    warn "$answer is lower than this folder's $current: a phone with a $current build refuses it until that is uninstalled."
  fi
  if [ "$answer" = "$(current_version)" ]; then
    say "Version: $answer, as it was."
  else
    set_version "$answer"
    say "Version: $current -> $answer (written into Cargo.toml and Cargo.lock)."
  fi
  VERSION="$answer"
}

check_version_on_github() {
  local newest
  say "Checking $VERSION against the releases on github.com/$REPO"
  newest="$(newest_github_version "$REPO")" ||
    die "Could not look up the releases on github.com/$REPO, so $VERSION can't be checked. Nothing was published." \
      "Check the connection and your GitHub login (gh auth status), then try again."
  if [ -n "$newest" ] && [ "$(version_number "$VERSION")" -le "$(version_number "$newest")" ]; then
    die "$VERSION isn't higher than $newest, the newest release on github.com/$REPO. Nothing was built or published." \
      "Run it again and choose $(next_version "$newest") or higher."
  fi
  say "$VERSION is higher than ${newest:-anything published}: it will be offered as an update."
}

# ---- Source -------------------------------------------------------------------------------------

SOURCE_ENTRIES=(README.md PRIVACY.md LICENSE BUILD.sh Cargo.toml Cargo.lock rust-toolchain.toml rustfmt.toml .gitignore
  crates android packaging docs scripts licenses fastlane)

stage_source() {
  local stage="$1" entry
  mkdir -p "$stage"
  for entry in "${SOURCE_ENTRIES[@]}"; do
    [ -e "$entry" ] || continue
    cp -a "$entry" "$stage/"
  done
  rm -rf "$stage/android/app/src/main/jniLibs" "$stage/android/app/src/main/java/uniffi" \
    "$stage/android/local.properties" "$stage/android/.kotlin"
  find "$stage" -type d \( -name target -o -name build -o -name .gradle \) -prune -exec rm -rf {} + 2>/dev/null || true

  local leaked
  leaked="$(find "$stage" -type f \( -name '*.jks' -o -name '*.keystore' -o -name '*.p12' -o -name '*.pfx' \
      -o -name '*.pem' -o -name '*.key' -o -name 'local.properties' -o -name '*.env' \
      -o -name 'build.log' \) 2>/dev/null || true)"
  if [ -n "$leaked" ]; then
    rm -rf "$stage"
    die "Refusing: key-shaped or private files are in the source:" "$leaked"
  fi
  leaked="$(grep -rlE "^-----BEGIN ([A-Z0-9]+ )*PRIVATE KEY" "$stage" 2>/dev/null || true)"
  if [ -n "$leaked" ]; then
    rm -rf "$stage"
    die "Refusing: a private key block is inside these files:" "$leaked"
  fi
  local candidate
  while IFS= read -r candidate; do
    if head -c 4 "$candidate" 2>/dev/null | od -An -tx1 | tr -d ' \n' | grep -qiE '^(feedfeed|cececece)$'; then
      rm -rf "$stage"
      die "Refusing: $candidate looks like a Java keystore."
    fi
  done < <(find "$stage" -type f -size -100k)
}

KEEP_ON_GITHUB=(screens .github)

push_source() {
  local message="$1" work clone branch entry keep others="" path deleted bad="" answer name email login
  command -v git >/dev/null 2>&1 || die "git is needed to push the source."
  work="$(mktemp -d)"
  clone="$work/repo"
  branch="$(gh repo view "$REPO" --json defaultBranchRef --jq '.defaultBranchRef.name // ""' 2>/dev/null || true)"
  branch="${branch:-main}"
  say "Fetching $REPO"
  if ! git clone --quiet "https://github.com/$REPO.git" "$clone" 2>/dev/null; then
    rm -rf "$work"
    die "Could not fetch $REPO, so nothing was pushed."
  fi
  if git -C "$clone" rev-parse --verify --quiet HEAD >/dev/null; then
    git -C "$clone" checkout --quiet "$branch" 2>/dev/null || {
      rm -rf "$work"
      die "$REPO has no $branch branch to add to, so nothing was pushed."
    }
  else
    git -C "$clone" checkout --quiet --orphan "$branch"
  fi

  stage_source "$work/stage"
  for entry in "${SOURCE_ENTRIES[@]}"; do
    rm -rf "${clone:?}/$entry"
    [ ! -e "$work/stage/$entry" ] || cp -a "$work/stage/$entry" "$clone/"
  done
  for keep in "${KEEP_ON_GITHUB[@]}"; do
    [ -e "$clone/$keep" ] || [ ! -e "$ROOT/$keep" ] || cp -a "$ROOT/$keep" "$clone/"
  done
  git -C "$clone" add -A

  while IFS= read -r path; do
    [ -n "$path" ] || continue
    printf '%s\n' "${SOURCE_ENTRIES[@]}" "${KEEP_ON_GITHUB[@]}" | grep -qxF -- "$path" || others+="$path"$'\n'
  done < <(git -C "$clone" ls-files | cut -d/ -f1 | sort -u)
  if [ -n "$others" ]; then
    say "On GitHub but not part of this source:"
    printf '%s' "$others" | sed 's/^/    /'
    if has_tty && ask_no "Remove them from $branch? They stay in the history."; then
      while IFS= read -r path; do
        [ -z "$path" ] || git -C "$clone" rm -r -q --cached -- "$path"
      done <<< "$others"
      others=""
    else
      say "They are kept."
    fi
  fi

  deleted="$(git -C "$clone" diff --cached --name-only --diff-filter=D)"
  while IFS= read -r path; do
    [ -n "$path" ] || continue
    if printf '%s\n' "${KEEP_ON_GITHUB[@]}" | grep -qxF -- "${path%%/*}" ||
      { [ -n "$others" ] && printf '%s' "$others" | grep -qxF -- "${path%%/*}"; }; then
      bad+="$path"$'\n'
    fi
  done <<< "$deleted"
  if [ -n "$bad" ]; then
    rm -rf "$work"
    die "Stopped, nothing was pushed: this would delete on GitHub what is to be kept:" "$bad"
  fi

  if git -C "$clone" diff --cached --quiet; then
    SOURCE_COMMIT="$(git -C "$clone" rev-parse HEAD)"
    rm -rf "$work"
    say "GitHub already has exactly this source (commit $SOURCE_COMMIT); nothing to push."
    return 0
  fi
  say "Changes compared with GitHub:"
  git -C "$clone" diff --cached --stat | tail -n 25
  if [ -n "$deleted" ]; then
    say "Deleted on GitHub because they're gone here:"
    printf '%s\n' "$deleted" | awk 'NR <= 50 { print "    " $0 } END { if (NR > 50) print "    ... and " NR - 50 " more" }'
  fi
  if has_tty; then
    ask "Commit message [$message]: " answer
    message="${answer:-$message}"
    if ! ask_yes "Push this to $REPO ($branch)?"; then
      rm -rf "$work"
      die "Nothing was pushed."
    fi
  fi
  name="$(git config --global user.name 2>/dev/null || true)"
  email="$(git config --global user.email 2>/dev/null || true)"
  if [ -z "$name" ] || [ -z "$email" ]; then
    login="$(gh api user --jq .login 2>/dev/null || true)"
    login="${login:-niix-release}"
    name="${name:-$login}"
    email="${email:-$login@users.noreply.github.com}"
  fi
  git -C "$clone" -c user.name="$name" -c user.email="$email" -c commit.gpgsign=false \
    commit --quiet -m "$message" || { rm -rf "$work"; die "Could not make the commit."; }
  if ! git -C "$clone" push --quiet origin "HEAD:refs/heads/$branch"; then
    rm -rf "$work"
    die "GitHub refused the push (did something change there in the meantime?). Nothing was overwritten."
  fi
  SOURCE_COMMIT="$(git -C "$clone" rev-parse HEAD)"
  rm -rf "$work"
  say "Source pushed to https://github.com/$REPO ($branch), commit $SOURCE_COMMIT."
}

release_state() {
  local tag="$1" file name size sha assets remote_size remote_digest pending=0
  shift
  assets="$(gh api "repos/$REPO/releases/tags/$tag" \
    --jq '.assets[] | [.name, (.size | tostring), (.digest // "")] | join("\t")' 2>/dev/null)" ||
    { printf 'the release is not there'; return 0; }
  for file in "$@"; do
    name="$(basename "$file")"
    size="$(stat -c %s "$file")"
    sha="$(ak_sha256 "$file")"
    remote_size="$(printf '%s\n' "$assets" | awk -F'\t' -v n="$name" '$1 == n { print $2; exit }')"
    remote_digest="$(printf '%s\n' "$assets" | awk -F'\t' -v n="$name" '$1 == n { print $3; exit }')"
    if [ "$remote_size" != "$size" ]; then
      printf '%s is %s bytes there, %s here' "$name" "${remote_size:-missing}" "$size"
      return 0
    fi
    if [ -z "$remote_digest" ]; then
      pending=1
    elif [ "$remote_digest" != "sha256:$sha" ]; then
      printf '%s has %s there, sha256:%s here' "$name" "$remote_digest" "$sha"
      return 0
    fi
  done
  if [ "$pending" = 1 ]; then printf 'pending'; else printf 'ok'; fi
}

use_pages_branch() {
  local current out
  current="$(gh api "repos/$REPO/pages" --jq '"\(.source.branch // "") \(.source.path // "")"' 2>/dev/null || true)"
  case "$current" in
    "gh-pages /" | "gh-pages ") return 0 ;;
  esac
  if out="$(gh api -X POST "repos/$REPO/pages" -f "source[branch]=gh-pages" -f "source[path]=/" 2>&1)"; then
    say "GitHub Pages turned on for the gh-pages branch."
    return 0
  fi
  case "$out" in
    *409* | *"already enabled"*)
      if gh api -X PUT "repos/$REPO/pages" -f "source[branch]=gh-pages" -f "source[path]=/" >/dev/null 2>&1; then
        if [ -n "${current// /}" ]; then
          say "GitHub Pages now serves the gh-pages branch (it served $current before)."
        else
          say "GitHub Pages serves the gh-pages branch."
        fi
        return 0
      fi
      ;;
  esac
  printf '%s\n' "$out" >&2
  die "Could not point GitHub Pages at the gh-pages branch." \
    "Set it in the repository's settings: Pages, Deploy from a branch, gh-pages, / (root)." \
    "Then publish again: the version is the same, and the parts already done are skipped or redone."
}

reupload() {
  local tag="$1"
  shift
  gh release upload "$tag" "$@" --repo "$REPO" --clobber >/dev/null 2>&1 || true
}

publish_release() {
  local tag="v$VERSION" list="$ROOT/.release/files" pages="$ROOT/.release/pages" files=() file
  local env="$ROOT/.release/env" notice pre_tag pre_notice site
  local flags=() attempt state latest
  [ -f "$list" ] && [ -f "$env" ] || die "Nothing was built to publish ($list is missing)."
  notice="$(ak_value "$env" NOTICE_NAME || true)"
  pre_tag="$(ak_value "$env" PRE_TAG || true)"
  pre_notice="$(ak_value "$env" PRE_NOTICE_NAME || true)"
  site="$(ak_value "$env" PAGES || true)"
  [ -n "$notice" ] && [ -n "$pre_tag" ] && [ -n "$pre_notice" ] && [ -n "$site" ] || die "$env is incomplete."
  mapfile -t files < "$list"
  [ "${#files[@]}" -gt 0 ] || die "Nothing was built to publish."
  for file in "${files[@]}"; do
    [ -s "$file" ] || die "$file is missing or empty."
  done
  [[ "${SOURCE_COMMIT:-}" =~ ^[0-9a-f]{40}$ ]] || die "There is no source commit for the release to point at."
  ! gh release view "$tag" --repo "$REPO" >/dev/null 2>&1 || die "$tag is already published on $REPO."
  if has_tty && ! ask_yes "Publish NiiX $VERSION ($tag) to $REPO?"; then
    die "Nothing was published. The source is on GitHub; the builds are in dist/."
  fi

  if target_has_flatpak; then
    say "Publishing the Flatpak repository to GitHub Pages"
    [ -d "$pages/.git" ] || die "The Flatpak repository wasn't prepared for publishing."
    git -C "$pages" checkout --quiet --orphan "release-$VERSION"
    git -C "$pages" add -A
    git -C "$pages" -c user.name=niix-release -c user.email=niix-release@users.noreply.github.com \
      -c commit.gpgsign=false commit --quiet -m "NiiX $VERSION"
    git -C "$pages" push --quiet --force origin "HEAD:gh-pages" || die "Could not publish the Flatpak repository."
    use_pages_branch
  fi

  if ! target_has_apk && [ "$PRERELEASE" = 0 ]; then
    rm -rf "$ROOT/.release/previous"
    if gh release download --repo "$REPO" --pattern "$notice" --dir "$ROOT/.release/previous" >/dev/null 2>&1; then
      cp "$ROOT/.release/previous/$notice" "$ROOT/dist/$notice"
      files+=("$ROOT/dist/$notice")
    fi
  fi

  say "Publishing the GitHub release $tag"
  flags=(--repo "$REPO" --target "$SOURCE_COMMIT" --title "NiiX $VERSION" --notes "$NIIX_NOTES")
  if [ "$PRERELEASE" = 1 ]; then flags+=(--prerelease); else flags+=(--latest); fi
  gh release create "$tag" "${files[@]}" "${flags[@]}" >/dev/null || die "GitHub didn't take the release."

  for attempt in 1 2 3 4 5; do
    state="$(release_state "$tag" "${files[@]}")"
    [ "$state" = ok ] && break
    [ "$attempt" -lt 5 ] || break
    if [ "$state" = pending ]; then
      warn "Waiting for GitHub to show the files' SHA-256"
      sleep 10
    else
      warn "The release on GitHub isn't right yet ($state); uploading again"
      sleep 5
      reupload "$tag" "${files[@]}"
    fi
  done
  [ "$state" = ok ] || die "The release on GitHub isn't right: $state." \
    "Fix it with: gh release upload $tag ${files[*]} --repo $REPO --clobber"
  for file in "${files[@]}"; do
    say "On GitHub: $(basename "$file"), $(stat -c %s "$file") bytes, SHA-256 $(ak_sha256 "$file")"
  done

  if [ "$PRERELEASE" = 1 ] && target_has_apk; then
    say "Publishing the notice to the pre-release channel"
    if ! gh release view "$pre_tag" --repo "$REPO" >/dev/null 2>&1; then
      gh release create "$pre_tag" --repo "$REPO" --target "$SOURCE_COMMIT" --prerelease \
        --title "Pre-release channel" \
        --notes "Holds the signed notice of the newest pre-release. Phones with \"Include pre-releases\" on read it." \
        >/dev/null || die "Could not make the pre-release channel."
    fi
    reupload "$pre_tag" "$ROOT/dist/$pre_notice"
    state="$(release_state "$pre_tag" "$ROOT/dist/$pre_notice")"
    [ "$state" = ok ] || [ "$state" = pending ] || die "The pre-release notice isn't right on GitHub: $state."
    say "$tag is a pre-release: offered only to phones with \"Include pre-releases\" on."
  else
    latest="$(gh api "repos/$REPO/releases/latest" --jq .tag_name 2>/dev/null || true)"
    [ "$latest" = "$tag" ] || die "$tag is published, but GitHub shows ${latest:-nothing} as the latest release, so apps wouldn't find it." \
      "Fix it with: gh release edit $tag --repo $REPO --latest"
    say "$tag is the latest release, so installed apps will find it."
  fi
  say "Published: https://github.com/$REPO/releases/tag/$tag"
  if target_has_flatpak; then
    say "Flatpak: $site/"
  fi
}

valid_repo() {
  [[ "$1" =~ ^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$ ]] || die "'$1' is not owner/name."
}

ask_repo() {
  if [ -z "$REPO" ]; then
    REPO="${NIIX_REPO:-$(remembered repo || true)}"
    if [ -z "$REPO" ]; then
      ask "GitHub repository to publish to, as owner/name (its main branch becomes this source) [$DEFAULT_REPO]: " REPO
      REPO="${REPO:-$DEFAULT_REPO}"
    fi
  fi
  valid_repo "$REPO"
  export NIIX_REPO="$REPO"
}

choose_repo() {
  ask_repo
  gh repo view "$REPO" >/dev/null 2>&1 || die "$REPO can't be reached with your GitHub login."
  remember repo "$REPO"
  export NIIX_REPO="$REPO"
}

choose_notes() {
  local notes="${NIIX_NOTES:-}"
  if [ -z "$notes" ]; then
    ask "What changed, in one line [Enter for \"NiiX $VERSION\"]: " notes
  fi
  notes="${notes:-NiiX $VERSION}"
  notes="${notes//$'\r'/}"
  export NIIX_NOTES="${notes//$'\n'/ }"
}

newest_apk() {
  local candidate
  for candidate in "dist/NiiX-$(current_version).apk" android/app/build/outputs/apk/full/release/app-full-release.apk \
      android/app/build/outputs/apk/full/debug/app-full-debug.apk; do
    [ -f "$candidate" ] && { printf '%s' "$candidate"; return 0; }
  done
  return 1
}

# ---- Doing it -----------------------------------------------------------------------------------

OBSOLETE_FILES=(
  android/app/src/main/java/app/niix/ui/UpdateDownloadDialog.kt
  android/app/src/main/res/layout/dialog_update_progress.xml
  android/app/src/play/AndroidManifest.xml
)

remove_obsolete() {
  local file
  for file in "${OBSOLETE_FILES[@]}"; do
    if [ -e "$file" ]; then
      rm -f -- "$file"
      say "Removed $file: it is no longer part of NiiX."
    fi
  done
  rmdir android/app/src/play 2>/dev/null || true
}

case "$MODE" in
  debug | release | playbundle | test | run | install | devicetests) remove_obsolete ;;
esac

if [ "$MODE" = release ]; then
  say "NiiX $(current_version): release ($TARGET$([ "$PUBLISH" = 1 ] && printf ', publish' || true)) on ${DISTRO:-an unrecognised distribution}"
else
  say "NiiX $(current_version): $MODE on ${DISTRO:-an unrecognised distribution}"
fi

if asks_version; then
  if [ "$PUBLISH" = 1 ]; then
    ask_repo
    choose_version publish
  else
    REPO="${NIIX_REPO:-$(default_repo)}"
    valid_repo "$REPO"
    case "$MODE" in
      release | playbundle) export NIIX_REPO="$REPO" ;;
    esac
    if [ "$MODE" = setversion ]; then choose_version set; else choose_version build; fi
  fi
  if [ "$PUBLISH" = 1 ] || [ "$MODE" = playbundle ] || { [ "$MODE" = release ] && target_has_apk; }; then
    choose_notes
  fi
fi

case "$MODE" in
  setup)
    need_packages base linux flatpak publish
    ensure_android_sdk
    ensure_android_rust
    check_wrapper
    say "Everything is set up. The toolchain is in $TOOLCHAIN."
    ;;

  debug)
    ensure_android
    scripts/build-android.sh debug
    mkdir -p dist
    cp android/app/build/outputs/apk/full/debug/app-full-debug.apk "dist/NiiX-$(current_version)-debug.apk"
    say "Built dist/NiiX-$(current_version)-debug.apk"
    ;;

  release)
    if target_has_apk; then ensure_android; else need_base; ensure_rust; fi
    target_has_flatpak && ensure_flatpak_tools
    need_keys
    export_keys
    ! target_has_apk || export_play_key
    if [ "$PUBLISH" = 1 ]; then
      ensure_gh
      choose_repo
      check_version_on_github
      flags=(--publish)
      [ "$PRERELEASE" = 0 ] || flags+=(--prerelease)
      scripts/release.sh "$TARGET" "${flags[@]}"
      push_source "NiiX $VERSION"
      publish_release
    else
      scripts/release.sh "$TARGET"
    fi
    ;;

  playbundle)
    ensure_android
    need_keys
    export_play_key
    scripts/release.sh play
    say "Everything for the Play Console is in dist/google-play; dist/google-play/UPLOAD.md says where"
    say "each file goes."
    ;;

  install)
    ensure_android_sdk
    apk="$(newest_apk)" || die "No APK is built yet. Build one first (option 1 or 4)."
    [ "$(adb get-state 2>/dev/null || true)" = device ] ||
      die "No phone is ready. Connect one over USB with USB debugging on, and allow this computer on it."
    say "Installing $apk"
    if ! out="$(adb install -r "$apk" 2>&1)"; then
      printf '%s\n' "$out" >&2
      case "$out" in
        *INSTALL_FAILED_UPDATE_INCOMPATIBLE*) die "The NiiX on the phone was signed with another key. Back it up, uninstall it, then install again." ;;
        *INSTALL_FAILED_VERSION_DOWNGRADE*) die "The phone has a newer NiiX than this APK." ;;
        *) die "Installing failed: the reason is above." ;;
      esac
    fi
    say "Installed."
    ;;

  devicetests)
    ensure_android
    scripts/device-test.sh
    ;;

  test)
    need_linux
    ensure_rust
    say "Formatting"
    cargo fmt --all -- --check || die "Formatting differs. Run: cargo fmt --all"
    say "Lints"
    cargo clippy --workspace --all-targets --features niix-ffi/cli -- -D warnings
    say "Tests"
    cargo test --workspace
    say "Every check passed."
    ;;

  run)
    need_linux
    ensure_rust
    cargo run --release -p niix-linux
    ;;

  setversion)
    say "The next release is NiiX $VERSION. Build it with option 1, 4, 9 or 10, or publish it with option 2, 3 or 11."
    ;;

  pushsource)
    need_base
    ensure_gh
    choose_repo
    push_source "Source $(current_version)"
    ;;

  auditzip)
    stage="$(mktemp -d)"
    stage_source "$stage/niix-rs"
    mkdir -p dist
    archive="dist/niix-rs-source-$(current_version).tar.gz"
    tar -czf "$archive" -C "$stage" niix-rs
    rm -rf "$stage"
    say "Wrote $archive (no keys, no build output)."
    ;;

  flathub)
    ensure_flatpak_tools
    ensure_gh
    choose_repo
    if ask_yes "Also build the submission here, as Flathub would, to check it (takes a while)?"; then
      scripts/flathub.sh --build
    else
      scripts/flathub.sh
    fi
    ;;

  createkeys) create_keys ;;
  showkeys) show_keys ;;
  backupkeys) backup_keys ;;

  clean)
    rm -rf dist .release flathub .flatpak-builder target android/.gradle android/build android/app/build \
      android/.kotlin android/app/src/main/jniLibs android/app/src/main/java/uniffi
    say "Build output deleted. The toolchain ($TOOLCHAIN) and the keys ($KEYS_HOME) are as they were."
    ;;
esac
