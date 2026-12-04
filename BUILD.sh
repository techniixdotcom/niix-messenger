#!/usr/bin/env bash
# BUILD.sh -- the one entry point for building, testing and publishing NiiX.
#
# Run it with no arguments for a menu, or give one of these:
#
#   ./BUILD.sh --setup              Install everything the other options need, and nothing else.
#   ./BUILD.sh --release            Build the signed Android release APK (into dist/).
#   ./BUILD.sh --publish            Build it and publish it to GitHub Releases: the source goes up
#                                   first, then the release with the APK and its signed update
#                                   notice, so installed apps find it.
#   ./BUILD.sh --prerelease         The same, as a pre-release: only phones with "Include
#                                   pre-releases" on are offered it.
#   ./BUILD.sh --debug              Build a debug APK. No signing key needed.
#   ./BUILD.sh --install            Install the newest built APK on the phone connected over USB.
#   ./BUILD.sh --device-tests       Build the debug APK, install it on the phone, start it and
#                                   watch it for 30 seconds.
#   ./BUILD.sh --test               Formatting, lints and every test.
#   ./BUILD.sh --run                Build and start the Linux app from source.
#   ./BUILD.sh --play-bundle        Build the Google Play bundle (.aab, without the updater).
#   ./BUILD.sh --push-source        Replace the source on GitHub with this folder, without a release.
#   ./BUILD.sh --audit-zip          Pack the source for a reviewer (no keys, no build output).
#   ./BUILD.sh --create-keys        Create the signing keys. Once, before the first signed build.
#   ./BUILD.sh --show-keys          Show the signing keys' fingerprints and where they are kept.
#   ./BUILD.sh --backup-keys[=DIR]  Copy all signing keys (~/.keys) to DIR/.keys and check the copy.
#   ./BUILD.sh --flathub-manifest   Write the Flathub submission for the published version.
#   ./BUILD.sh --clean              Delete all build output. The toolchain and the keys stay.
#
# --target chooses what --release, --publish and --prerelease work on:
#
#   --target=apk      The Android APK (the default).  --apk is short for this.
#   --target=flatpak  The Linux Flatpak, in a signed repository and as a .flatpak bundle.
#   --target=both     Both, with the same version, on one release.
#
# Everything needed is set up automatically. The JDK, the Android SDK and NDK, Rust and
# cargo-ndk go into ~/.niix-toolchain (NIIX_TOOLCHAIN_DIR to change it), without root, and are
# reused by every later run; downloads are checked against their published checksums. Libraries
# the Linux app links to (GTK, libadwaita, GStreamer), protoc, cmake, flatpak and the GitHub CLI
# come from your distribution: on Arch, Debian, Ubuntu, Fedora and openSUSE the script lists
# what is missing and installs it with sudo once you say yes.
#
# Keys live outside the project, in ~/.keys (KEYS_HOME), shared with the other apps' build
# scripts: the Android key all apps use in ~/.keys/android, NiiX's own in ~/.keys/niix-rs.
# The settings below are remembered in ~/.config/niix-rs:
#
#   NIIX_REPO=owner/name   the GitHub repository to publish to (asked the first time)
#   NIIX_NOTES="..."       the release's one-line notes (asked when publishing)
#   NIIX_VERSION=1.2.3     the version to build (asked at every build; it must be higher than the
#                          newest version on GitHub, and the next one after that is suggested)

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

say() { printf '==> %s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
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

# Questions go to the terminal itself: the log pipe could hold a prompt back.
ask() {
  local __ask_prompt="$1" __ask_var="$2" __ask_reply=""
  if { true > /dev/tty; } 2>/dev/null; then
    printf '%s' "$__ask_prompt" > /dev/tty
    IFS= read -r __ask_reply < /dev/tty || __ask_reply=""
  else
    printf '%s' "$__ask_prompt"
    IFS= read -r __ask_reply || __ask_reply=""
  fi
  printf -v "$__ask_var" '%s' "$__ask_reply"
}

# Yes unless the answer starts with n.
ask_yes() {
  local answer
  ask "$1 [Y/n] " answer
  [[ ! "$answer" =~ ^[Nn] ]]
}

# A yes/no question whose answer is no unless "y" is typed.
ask_no() {
  local answer
  ask "$1 [y/N] " answer
  [[ "$answer" =~ ^[Yy] ]]
}

has_tty() {
  { true > /dev/tty; } 2>/dev/null
}

# Runs an interactive program on the terminal, outside the log.
on_tty() {
  if { true > /dev/tty; } 2>/dev/null; then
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

# ---- What to do ---------------------------------------------------------------------------------

MODE=""
TARGET=""
PUBLISH=0
PRERELEASE=0
BACKUP_DIR="${NIIX_BACKUP_DIR:-}"

show_menu() {
  local choice
  ask "$(printf '%s\n' \
    'What would you like to do?' \
    '  1) Build a signed release APK' \
    '  2) Build a signed release APK and publish it to GitHub Releases' \
    '  3) Build a pre-release APK and publish it (offered only with "Include pre-releases" on)' \
    '  4) Build a debug APK (no signing key needed)' \
    '  5) Install the built APK on a connected phone' \
    '  6) Run tests on a connected phone' \
    '  7) Run the test suite' \
    '  8) Build and start the Linux app' \
    '  9) Build the Linux app (Flatpak)' \
    ' 10) Build both: signed release APK and Linux Flatpak' \
    ' 11) Build both and publish both to GitHub Releases (APK and Flatpak on one release)' \
    ' 12) Build a Google Play bundle (.aab, no self-updater)' \
    ' 13) Push source to GitHub (no release)' \
    ' 14) Package a source archive for a reviewer (no keys)' \
    ' 15) Write the Flathub submission for the published version' \
    ' 16) Create signing keys (once, before your first signed build)' \
    ' 17) Show the signing keys' \
    ' 18) Back up all signing keys (~/.keys)' \
    ' 19) Delete all build output' \
    ' 20) Set up everything needed, and nothing else' \
    'Enter a number [1-20]: ')" choice
  case "$choice" in
    1) MODE=release; TARGET=apk ;;
    2) MODE=release; TARGET=apk; PUBLISH=1 ;;
    3) MODE=release; TARGET=apk; PUBLISH=1; PRERELEASE=1 ;;
    4) MODE=debug ;;
    5) MODE=install ;;
    6) MODE=devicetests ;;
    7) MODE="test" ;;
    8) MODE=run ;;
    9) MODE=release; TARGET=flatpak ;;
    10) MODE=release; TARGET=both ;;
    11) MODE=release; TARGET=both; PUBLISH=1 ;;
    12) MODE=playbundle ;;
    13) MODE=pushsource ;;
    14) MODE=auditzip ;;
    15) MODE=flathub ;;
    16) MODE=createkeys ;;
    17) MODE=showkeys ;;
    18) MODE=backupkeys ;;
    19) MODE=clean ;;
    20) MODE=setup ;;
    *) die "'$choice' isn't one of the options above." ;;
  esac
}

if [ $# -eq 0 ]; then
  show_menu
else
  for arg in "$@"; do
    case "$arg" in
      --setup) MODE=setup ;;
      --release) MODE=release ;;
      --publish) MODE=release; PUBLISH=1 ;;
      --prerelease) MODE=release; PUBLISH=1; PRERELEASE=1 ;;
      --debug) MODE=debug ;;
      --install) MODE=install ;;
      --device-tests) MODE=devicetests ;;
      --test) MODE="test" ;;
      --run) MODE=run ;;
      --play-bundle) MODE=playbundle ;;
      --push-source) MODE=pushsource ;;
      --audit-zip) MODE=auditzip ;;
      --create-keys) MODE=createkeys ;;
      --show-keys) MODE=showkeys ;;
      --backup-keys) MODE=backupkeys ;;
      --backup-keys=*) MODE=backupkeys; BACKUP_DIR="${arg#--backup-keys=}" ;;
      --flathub-manifest) MODE=flathub ;;
      --clean) MODE=clean ;;
      --target=*) TARGET="${arg#--target=}" ;;
      --apk) TARGET=apk ;;
      --flatpak) TARGET=flatpak ;;
      --both) TARGET=both ;;
      -h|--help)
        awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "${BASH_SOURCE[0]}"
        exit 0
        ;;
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

# The packages for one need, by distribution. "base" is every build's (compilers, protoc,
# cmake); "linux" is what the Linux app links to; "flatpak" packs it; "publish" releases it.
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

# Installs whatever the given needs are missing, after asking once.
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

# For a distribution this doesn't know: the commands that must exist.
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

# Checks a download against a checksum; deletes it and stops if they differ.
check_sum() {
  local file="$1" kind="$2" expected="$3" label="$4" actual
  [ -n "$expected" ] || { rm -f "$file"; die "No checksum was published for $label, so it was not used."; }
  case "$kind" in
    sha256) actual="$(sha256sum "$file" | cut -d' ' -f1)" ;;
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
    # rustup is already installed (on Arch, the rustup package): it's used as it is.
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
  # The project's own channel, whatever else is the default.
  export RUSTUP_TOOLCHAIN="$RUST_CHANNEL"
  say "Rust: $(rustc --version)"
}

ensure_android_rust() {
  ensure_rust
  rustup target add --toolchain "$RUST_CHANNEL" aarch64-linux-android armv7-linux-androideabi >/dev/null ||
    die "The Android targets for Rust could not be installed."
  if ! command -v cargo-ndk >/dev/null 2>&1; then
    say "Installing cargo-ndk"
    # Built with the default toolchain: it's a tool, not part of NiiX.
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
  local archive="$TOOLCHAIN/jdk.tar.gz" sums="$TOOLCHAIN/jdk.sha256" final
  final="$(curl -fL --retry 3 --proto '=https' --tlsv1.2 -sS -o "$archive" -w '%{url_effective}' \
    "https://api.adoptium.net/v3/binary/latest/$JDK_FEATURE/ga/linux/$ARCH/jdk/hotspot/normal/eclipse")" ||
    die "Could not download the JDK."
  download "$final.sha256.txt" "$sums"
  check_sum "$archive" sha256 "$(cut -d' ' -f1 < "$sums")" "JDK"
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

# The newest sdkmanager in the SDK. Updating the tools from themselves can leave the new ones in
# cmdline-tools/latest-2, so each copy's own version decides, not its folder's name.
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

# Puts the command-line tools into $SDK, checked against the checksum in Google's own list.
bootstrap_cmdline_tools() {
  local list="$TOOLCHAIN/repository2-3.xml" name sha zip="$TOOLCHAIN/cmdline-tools.zip"
  say "Setting up the Android SDK in $SDK"
  download "https://dl.google.com/android/repository/repository2-3.xml" "$list"
  name="$(grep -oE 'commandlinetools-linux-[0-9]+_latest\.zip' "$list" | sort -t- -k3 -n | tail -n 1)"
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
  local status
  set +o pipefail
  yes 2>/dev/null | "$SDKMANAGER" --sdk_root="$SDK" "$@" >/dev/null
  status=${PIPESTATUS[1]}
  set -o pipefail
  [ "$status" -eq 0 ] || die "sdkmanager could not install: $*"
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
  yes 2>/dev/null | "$SDKMANAGER" --sdk_root="$SDK" --licenses >/dev/null 2>&1
  set -o pipefail

  # Command-line tools older than Google's package list misread it: bring them up to date once.
  local marker="$SDK/.niix-cmdline-tools-checked"
  if [ ! -f "$marker" ] || [ -n "$(find "$marker" -mtime +30 2>/dev/null)" ]; then
    if "$SDKMANAGER" --sdk_root="$SDK" --list 2>&1 | grep -q "only understands SDK XML versions"; then
      say "Updating the Android command-line tools"
      sdk_install "cmdline-tools;latest"
      find_sdkmanager || die "The updated command-line tools can't be found."
    fi
    touch "$marker"
  fi

  local wanted=() list ndk build_tools
  [ -d "$SDK/platform-tools" ] || wanted+=("platform-tools")
  [ -d "$SDK/platforms/$SDK_PLATFORM" ] || wanted+=("platforms;$SDK_PLATFORM")
  if ! ls -d "$SDK"/build-tools/36.* >/dev/null 2>&1 || ! ls -d "$SDK"/ndk/[0-9]* >/dev/null 2>&1; then
    list="$("$SDKMANAGER" --sdk_root="$SDK" --list 2>/dev/null)" || die "sdkmanager could not list the packages."
    if ! ls -d "$SDK"/build-tools/36.* >/dev/null 2>&1; then
      build_tools="$(printf '%s\n' "$list" | grep -oE '^ *build-tools;36\.[0-9.]+ ' | tr -d ' ' | sort -uV | tail -n 1)"
      [ -n "$build_tools" ] || die "sdkmanager offers no build-tools 36."
      wanted+=("$build_tools")
    fi
    if ! ls -d "$SDK"/ndk/[0-9]* >/dev/null 2>&1; then
      ndk="$(printf '%s\n' "$list" | grep -oE '^ *ndk;[0-9.]+ ' | tr -d ' ' | sort -uV | tail -n 1)"
      [ -n "$ndk" ] || die "sdkmanager offers no NDK."
      wanted+=("$ndk")
    fi
  fi
  if [ ${#wanted[@]} -gt 0 ]; then
    say "Installing into the Android SDK: ${wanted[*]} (this takes a few minutes)"
    sdk_install "${wanted[@]}"
  fi

  export ANDROID_HOME="$SDK" ANDROID_SDK_ROOT="$SDK"
  ANDROID_NDK_HOME="$(ls -d "$SDK"/ndk/[0-9]* 2>/dev/null | sort -V | tail -n 1 || true)"
  [ -n "$ANDROID_NDK_HOME" ] || die "No NDK is installed in $SDK."
  export ANDROID_NDK_HOME
  local tools
  tools="$(ls -d "$SDK"/build-tools/[0-9]* 2>/dev/null | sort -V | tail -n 1 || true)"
  [ -n "$tools" ] || die "No build-tools are installed in $SDK."
  export PATH="$SDK/platform-tools:$tools:$PATH"
  printf 'sdk.dir=%s\n' "$SDK" > android/local.properties
  say "Android SDK: $SDK (NDK $(basename "$ANDROID_NDK_HOME"))"
}

# The Gradle wrapper runs code, so it must be the one Gradle published.
readonly WRAPPER_SHA256="7d3a4ac4de1c32b59bc6a4eb8ecb8e612ccd0cf1ae1e99f66902da64df296172"
check_wrapper() {
  local actual
  actual="$(sha256sum android/gradle/wrapper/gradle-wrapper.jar | cut -d' ' -f1)"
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

KEYS_HOME="${KEYS_HOME:-$HOME/.keys}"
[ -f "$ROOT/scripts/android-keys.sh" ] || die "scripts/android-keys.sh is missing. Unzip the whole project into an empty folder."
# shellcheck source=scripts/android-keys.sh
source "$ROOT/scripts/android-keys.sh"
RS_KEYS="$KEYS_HOME/niix-rs"
# The old app's keys, where its BUILD.sh keeps them. Those that exist are used as they are, so
# the Rust app signs with the same keys: nothing is copied, moved or replaced.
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

# The update key and APK certificate exposed with the old app's original key files: anyone
# holding those can sign as NiiX, so nothing is ever signed with either.
EXPOSED_UPDATE_KEY="9a6e9d9d475afb2945e5bb8afab19062058e131e4caafc44a76a41967973d4d8"
EXPOSED_APK_CERT="055ac0d3b49f020a1555d66d5c373ba9094f8966c9f8ff4b260847e8de8a3b30"

# A public key given as 64 hex digits (the old app's update-key.pub) or as base64, as base64.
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
  AK_JAVA_HOME="$JAVA_HOME"
  AK_APKSIGNER="$(command -v apksigner || true)"
  export AK_KEYTOOL AK_JAVA_HOME AK_APKSIGNER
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

# Stops if a key is one of those exposed with the old app's original key files.
check_not_exposed() {
  local public
  if [ -f "$UPDATE_KEY_FILE" ]; then
    public="$(niix_release public-key "$UPDATE_KEY_FILE")" || die "$UPDATE_KEY_FILE can't be read as an update key."
    [ "$(public_key_hex "$public")" != "$EXPOSED_UPDATE_KEY" ] ||
      die "$UPDATE_KEY_FILE is the update key that was exposed. Nothing was signed with it." \
          "Move it away, then make a new one with option 16."
  fi
  # The APK key is only used for an APK. Its certificate must be read, or the check can't be
  # trusted: no reading means no build.
  if target_has_apk && ak_shared_exists; then
    local digest
    use_keytool
    digest="$(ak_shared_digest)" ||
      die "Could not read the certificate of $AK_SHARED_KS." "Check the password in $AK_SHARED_ENV."
    digest="$(printf '%s' "$digest" | tr -d ':' | tr '[:upper:]' '[:lower:]')"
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
    # The same form as the old app's, so either script can use it.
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
    say "Back them up now (option 18), to two places that are offline. Without them no update can"
    say "ever be signed again; anyone who has them can sign one."
  fi
}

# Offers to make the keys when an option needs them and there are none yet.
need_keys() {
  keys_complete && return 0
  say "The signing keys aren't all made yet."
  ask_yes "Make the missing ones now, in $KEYS_HOME?" || die "Signed builds need the keys (option 16)."
  create_keys
}

# Sets what the release scripts read from the keys.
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
  NIIX_KEYSTORE="$(play_value storeFile)" || die "$PLAY_PROPS has no storeFile."
  NIIX_KEYSTORE_PASSWORD="$(play_value storePassword)" || die "$PLAY_PROPS has no storePassword."
  NIIX_KEY_ALIAS="$(play_value keyAlias)" || die "$PLAY_PROPS has no keyAlias."
  NIIX_KEY_PASSWORD="$(play_value keyPassword || printf '%s' "$NIIX_KEYSTORE_PASSWORD")"
  export NIIX_KEYSTORE NIIX_KEYSTORE_PASSWORD NIIX_KEY_ALIAS NIIX_KEY_PASSWORD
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
  # A typed ~ is not expanded by read: it is done here.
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

current_version() {
  awk '/^\[workspace.package\]/ { inside = 1; next } /^\[/ { inside = 0 }
       inside && /^version *= *"/ { gsub(/.*= *"|".*/, ""); print; exit }' Cargo.toml
}

set_version() {
  local new="$1"
  awk -v new="$new" '/^\[workspace.package\]/ { inside = 1; print; next } /^\[/ { inside = 0 }
       inside && !done && /^version *= *"/ { print "version = \"" new "\""; done = 1; next } { print }' \
    Cargo.toml > Cargo.toml.new && mv Cargo.toml.new Cargo.toml
  [ "$(current_version)" = "$new" ] || die "Could not set the version in Cargo.toml."
  cargo update --workspace --offline >/dev/null 2>&1 || cargo update --workspace >/dev/null ||
    die "Could not update Cargo.lock for version $new."
}

valid_version() {
  [[ "$1" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]] && [ "${BASH_REMATCH[2]}" -lt 100 ] && [ "${BASH_REMATCH[3]}" -lt 100 ]
}

version_number() {
  local major minor patch
  IFS=. read -r major minor patch <<< "$1"
  printf '%d' "$((10#$major * 10000 + 10#$minor * 100 + 10#$patch))"
}

next_version() {
  local major minor patch
  IFS=. read -r major minor patch <<< "$1"
  if [ "$((10#$patch))" -lt 99 ]; then
    printf '%d.%d.%d' "$((10#$major))" "$((10#$minor))" "$((10#$patch + 1))"
  elif [ "$((10#$minor))" -lt 99 ]; then
    printf '%d.%d.0' "$((10#$major))" "$((10#$minor + 1))"
  else
    printf '%d.0.0' "$((10#$major + 1))"
  fi
}

# Every release and tag name on GitHub, one per line: through the GitHub CLI when it is logged
# in (which also sees private repositories and drafts), otherwise through the public API.
# Fails if GitHub couldn't be asked.
github_tag_names() {
  local repo="$1" kind page body code names
  if command -v gh >/dev/null 2>&1 && gh auth status >/dev/null 2>&1; then
    gh api --paginate "repos/$repo/releases?per_page=100" --jq '.[].tag_name' || return 1
    gh api --paginate "repos/$repo/tags?per_page=100" --jq '.[].name' || return 1
    return 0
  fi
  for kind in releases tags; do
    page=1
    while [ "$page" -le 100 ]; do
      body="$(mktemp)"
      code="$(curl -sS --retry 3 --retry-delay 2 --proto '=https' --tlsv1.2 -o "$body" -w '%{http_code}' \
        -H 'Accept: application/vnd.github+json' \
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

# The highest version published on GitHub as a release or tag (v1.2.3), or nothing if there is
# none yet. Fails if GitHub couldn't be asked.
newest_github_version() {
  local repo="$1" names name version best="" best_number=-1
  names="$(github_tag_names "$repo")" || return 1
  while IFS= read -r name; do
    version="${name#v}"
    valid_version "$version" || continue
    if [ "$(version_number "$version")" -gt "$best_number" ]; then
      best="$version"
      best_number="$(version_number "$version")"
    fi
  done <<< "$names"
  printf '%s' "$best"
}

# Asks which version to build, suggesting the one after the newest on GitHub, and refuses any
# that isn't higher than it: a version that is already out, or lower, would never reach anyone
# as an update. Publishing stops if GitHub can't be asked; a build that isn't published goes on
# after a warning.
choose_version() {
  local repo="${REPO:-${NIIX_REPO:-$(remembered repo || printf '%s' "$DEFAULT_REPO")}}"
  local current newest="" suggested answer checked=1
  current="$(current_version)"
  valid_version "$current" || die "The version in Cargo.toml ($current) must be like 1.2.3."
  say "Looking up the newest version on github.com/$repo"
  if newest="$(newest_github_version "$repo")"; then
    if [ -z "$newest" ]; then
      say "Nothing is published there yet."
      suggested="$current"
    else
      say "Newest on GitHub: $newest. This folder is at $current."
      if [ "$(version_number "$current")" -gt "$(version_number "$newest")" ]; then
        suggested="$current"
      else
        suggested="$(next_version "$newest")"
      fi
    fi
  else
    checked=0
    [ "$PUBLISH" = 0 ] || die "Could not look up the versions on github.com/$repo, so the version can't be checked." \
      "Check the connection and your GitHub login (gh auth login), then try again."
    warn "Could not look up the versions on github.com/$repo; the version can't be checked against them."
    suggested="$current"
  fi
  answer="${NIIX_VERSION:-}"
  if [ -z "$answer" ]; then
    ask "Version to build [Enter for $suggested]: " answer
    answer="${answer:-$suggested}"
  fi
  answer="${answer#v}"
  valid_version "$answer" || die "'$answer' is not a version like 1.2.3 (the last two parts below 100)."
  if [ "$checked" = 1 ] && [ -n "$newest" ] &&
    [ "$(version_number "$answer")" -le "$(version_number "$newest")" ]; then
    die "$answer isn't higher than $newest, the newest version on GitHub. Choose $(next_version "$newest") or higher."
  fi
  if [ "$PUBLISH" = 1 ] && gh release view "v$answer" --repo "$repo" >/dev/null 2>&1; then
    die "v$answer is already published. Choose a higher version."
  fi
  if [ "$answer" != "$current" ]; then
    set_version "$answer"
    say "Version set to $answer in Cargo.toml."
  fi
  VERSION="$answer"
}

# ---- Source -------------------------------------------------------------------------------------

# Only these go into the published source and the reviewer's archive. A new file in the folder
# stays private until it is added here on purpose.
SOURCE_ENTRIES=(README.md LICENSE BUILD.sh Cargo.toml Cargo.lock rust-toolchain.toml rustfmt.toml .gitignore
  crates android packaging docs scripts licenses)

stage_source() {
  local stage="$1" entry
  mkdir -p "$stage"
  for entry in "${SOURCE_ENTRIES[@]}"; do
    [ -e "$entry" ] || continue
    cp -a "$entry" "$stage/"
  done
  rm -rf "$stage/android/.gradle" "$stage/android/build" "$stage/android/app/build" \
    "$stage/android/app/src/main/jniLibs" "$stage/android/app/src/main/java/uniffi" \
    "$stage/android/local.properties" "$stage/android/.kotlin"
  find "$stage" -type d \( -name target -o -name build -o -name .gradle \) -prune -exec rm -rf {} + 2>/dev/null || true

  # Second and third guards: by name, then by content. A leaked key can't be unleaked.
  local leaked
  leaked="$(find "$stage" -type f \( -name '*.jks' -o -name '*.keystore' -o -name '*.p12' -o -name '*.pfx' \
      -o -name '*.pem' -o -name '*.key' -o -name 'local.properties' -o -name '*.env' -o -name 'signing.env' \
      -o -name 'build.log' \) 2>/dev/null || true)"
  if [ -n "$leaked" ]; then
    rm -rf "$stage"
    die "Refusing: key-shaped or private files are in the source:" "$leaked"
  fi
  # A real key file has the marker at the start of a line. Code that recognises the marker (as
  # update.rs does, in quotes) has it inside a line, and isn't a key.
  if grep -rlE "^-----BEGIN ([A-Z0-9]+ )*PRIVATE KEY" "$stage" >/dev/null 2>&1; then
    leaked="$(grep -rlE "^-----BEGIN ([A-Z0-9]+ )*PRIVATE KEY" "$stage")"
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

# Replaces the repository's main branch with this source; sets SOURCE_COMMIT.
# Kept as they are on GitHub: added from here only if GitHub doesn't have them yet.
KEEP_ON_GITHUB=(screens .github)

# Puts this folder's source on GitHub as one normal commit on top of what is there: nothing is
# force-pushed and the history stays. What belongs to the source (SOURCE_ENTRIES) is mirrored
# exactly, so a file deleted here goes there too. KEEP_ON_GITHUB stays as GitHub has it.
# Anything else on GitHub is shown and kept unless removing it is confirmed. The changes are
# shown before anything is pushed. Sets SOURCE_COMMIT, the commit a release points at.
push_source() {
  local message="$1" work clone branch entry keep others="" path deleted bad="" answer name email login
  command -v git >/dev/null 2>&1 || die "git is needed to push the source."
  work="$(mktemp -d)"
  clone="$work/repo"
  branch="$(gh repo view "$REPO" --json defaultBranchRef --jq '.defaultBranchRef.name // ""' 2>/dev/null || true)"
  branch="${branch:-main}"
  say "Fetching $REPO"
  gh auth setup-git >/dev/null 2>&1 || true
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

  # Whatever else is on GitHub (an older project's folders, say).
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

  # Checked, not trusted: only the source and what was just agreed to goes.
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
    # awk reads to the end: head would stop early, and the write into the closed pipe would
    # stop the whole script.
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

# The size and SHA-256 GitHub has for each of a release's files compared with the ones here:
# "ok", "pending" when only GitHub's SHA-256 isn't shown yet, or what is wrong.
release_state() {
  local tag="$1" file name size sha assets remote_size remote_digest pending=0
  shift
  # One line per file: name, size, digest (empty while GitHub hasn't worked it out).
  assets="$(gh api "repos/$REPO/releases/tags/$tag" \
    --jq '.assets[] | [.name, (.size | tostring), (.digest // "")] | join("\t")' 2>/dev/null)" ||
    { printf 'the release is not there'; return 0; }
  for file in "$@"; do
    name="$(basename "$file")"
    size="$(stat -c %s "$file")"
    sha="$(sha256sum "$file" | cut -d' ' -f1)"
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

# Makes GitHub Pages serve the gh-pages branch, where the Flatpak repository is: turned on if
# it is off, switched over if it serves something else, left alone if it already serves it.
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
      # On already, for something else (the branch it serves is only readable sometimes).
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

# Uploads the files of a release again, replacing what is there.
reupload() {
  local tag="$1"
  shift
  gh release upload "$tag" "$@" --repo "$REPO" --clobber >/dev/null 2>&1 || true
}

# Publishes what scripts/release.sh built: the Flatpak repository to GitHub Pages, then the
# release v<version> at the commit push_source made, then checks it the way the apps will:
# every file complete with GitHub's SHA-256 matching, and the release the latest one (a
# pre-release instead goes to the pre-release channel).
publish_release() {
  local tag="v$VERSION" list="$ROOT/.release/files" pages="$ROOT/.release/pages" files=() file
  local notice=niix-android.notice pre_tag=prerelease-channel pre_notice=niix-android-pre.notice
  local flags=() attempt state latest
  [ -f "$list" ] || die "Nothing was built to publish ($list is missing)."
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
    # The Flatpak repository keeps its own history, so the branch is one commit each time.
    git -C "$pages" checkout --quiet --orphan "release-$VERSION"
    git -C "$pages" add -A
    git -C "$pages" -c user.name=niix-release -c user.email=niix-release@users.noreply.github.com \
      -c commit.gpgsign=false commit --quiet -m "NiiX $VERSION"
    git -C "$pages" push --quiet --force origin "HEAD:gh-pages" || die "Could not publish the Flatpak repository."
    use_pages_branch
  fi

  if ! target_has_apk && [ "$PRERELEASE" = 0 ]; then
    # Phones read the notice from the latest release, so the last one is carried forward.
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

  # A failed upload can leave a broken file behind, and the notice's SHA-256 wouldn't match.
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
    say "On GitHub: $(basename "$file"), $(stat -c %s "$file") bytes, SHA-256 $(sha256sum "$file" | cut -d' ' -f1)"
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
    say "Flatpak: https://${REPO%%/*}.github.io/${REPO#*/}/"
  fi
}

choose_repo() {
  REPO="${NIIX_REPO:-$(remembered repo || true)}"
  if [ -z "$REPO" ]; then
    ask "GitHub repository to publish to, as owner/name (its main branch becomes this source) [$DEFAULT_REPO]: " REPO
    REPO="${REPO:-$DEFAULT_REPO}"
  fi
  [[ "$REPO" =~ ^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$ ]] || die "'$REPO' is not owner/name."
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

# Files earlier versions of NiiX had and this one doesn't. Unzipping a newer version over an
# older one leaves them behind, and some would stop the build.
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
  say "NiiX $(current_version): release ($TARGET${PUBLISH:+$([ "$PUBLISH" = 1 ] && printf ', publish')}) on ${DISTRO:-an unrecognised distribution}"
else
  say "NiiX $(current_version): $MODE on ${DISTRO:-an unrecognised distribution}"
fi

case "$MODE" in
  setup)
    need_packages base linux flatpak publish
    ensure_rust
    ensure_android_sdk
    ensure_android_rust
    check_wrapper
    say "Everything is set up. The toolchain is in $TOOLCHAIN."
    ;;

  debug)
    ensure_android
    choose_version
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
    if [ "$PUBLISH" = 1 ]; then
      ensure_gh
      choose_repo
      choose_version
      choose_notes
      # Built first, so nothing goes to GitHub unless the build worked. Then the source, so
      # the release points at exactly what it was built from, then the release.
      flags=(--publish)
      [ "$PRERELEASE" = 0 ] || flags+=(--prerelease)
      scripts/release.sh "$TARGET" "${flags[@]}"
      push_source "NiiX $VERSION"
      publish_release
    else
      # Not published: the repository only goes into the links the builds carry.
      export NIIX_REPO="${NIIX_REPO:-$(remembered repo || printf '%s' "$DEFAULT_REPO")}"
      choose_version
      scripts/release.sh "$TARGET"
    fi
    ;;

  playbundle)
    ensure_android
    need_keys
    export_play_key
    export NIIX_REPO="${NIIX_REPO:-$(remembered repo || printf '%s' "$DEFAULT_REPO")}"
    choose_version
    scripts/release.sh play
    say "Upload dist/NiiX-$(current_version).aab in the Play Console. The first time, choose Play App"
    say "Signing and give Google the upload key's certificate: $NIIX_KEYSTORE"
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
