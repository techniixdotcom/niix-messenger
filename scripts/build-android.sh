#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

ABIS=(arm64-v8a armeabi-v7a)
TARGETS=(aarch64-linux-android armv7-linux-androideabi)
MIN_API=29
MODE="${1:-debug}"

fail() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

case "$MODE" in
    debug|release|play|fdroid) ;;
    *) fail "usage: scripts/build-android.sh [debug|release|play|fdroid]
  debug    an unsigned-for-release APK to try out (app/build/outputs/apk/full/debug/)
  release  the signed APK that updates itself (needs NIIX_KEYSTORE and friends)
  play     the signed bundle for Google Play, without the updater (needs NIIX_KEYSTORE and friends)
  fdroid   only the Rust libraries and their Kotlin bindings, for F-Droid's build server, which
           then builds the fdroid flavour with Gradle and signs it itself" ;;
esac

command -v cargo >/dev/null || fail "Rust is not installed. See https://rustup.rs"
command -v cargo-ndk >/dev/null || fail "cargo-ndk is not installed. Run: cargo install cargo-ndk"
command -v cmake >/dev/null || fail "cmake is not installed (the Opus codec for calls is built with it). Install it with your package manager."
[ -n "${ANDROID_NDK_HOME:-}" ] || fail "ANDROID_NDK_HOME is not set. Point it at an installed Android NDK."
[ -d "$ANDROID_NDK_HOME" ] || fail "ANDROID_NDK_HOME ($ANDROID_NDK_HOME) is not a directory."
[ -n "${ANDROID_HOME:-}" ] || [ -f android/local.properties ] || fail "ANDROID_HOME is not set and android/local.properties does not exist."

for target in "${TARGETS[@]}"; do
    rustup target list --installed | grep -qx "$target" || rustup target add "$target"
done

if [ "$MODE" = release ] || [ "$MODE" = play ]; then
    [ -n "${NIIX_KEYSTORE:-}" ] || fail "A $MODE build needs NIIX_KEYSTORE, NIIX_KEYSTORE_PASSWORD and NIIX_KEY_ALIAS. Run ./BUILD.sh, which sets them from your keys."
    [ -f "$NIIX_KEYSTORE" ] || fail "NIIX_KEYSTORE ($NIIX_KEYSTORE) does not exist."
    [ -n "${NIIX_KEYSTORE_PASSWORD:-}" ] || fail "NIIX_KEYSTORE_PASSWORD is not set."
    [ -n "${NIIX_KEY_ALIAS:-}" ] || fail "NIIX_KEY_ALIAS is not set."
fi
if [ "$MODE" = play ] || [ "$MODE" = fdroid ]; then
    unset NIIX_UPDATE_KEY NIIX_UPDATE_STANDBY_KEY NIIX_UPDATE_URL NIIX_UPDATE_PRE_URL
fi

JNI_DIR=android/app/src/main/jniLibs
BINDINGS_DIR=android/app/src/main/java

rm -rf "$JNI_DIR" "$BINDINGS_DIR/uniffi"

ndk_args=()
for abi in "${ABIS[@]}"; do
    ndk_args+=(-t "$abi")
done
cargo ndk "${ndk_args[@]}" --platform "$MIN_API" -o "$JNI_DIR" build --release -p niix-ffi

for abi in "${ABIS[@]}"; do
    [ -f "$JNI_DIR/$abi/libniix_ffi.so" ] || fail "The library for $abi was not built."
done

cargo build -p niix-ffi
HOST_LIB="$(cargo metadata --format-version 1 --no-deps | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/debug/libniix_ffi.so"
[ -f "$HOST_LIB" ] || fail "The host library ($HOST_LIB) was not built."
cargo run -q -p niix-ffi --features cli --bin uniffi-bindgen -- \
    generate --library "$HOST_LIB" --language kotlin --no-format --out-dir "$BINDINGS_DIR"
[ -f "$BINDINGS_DIR/uniffi/niix_ffi/niix_ffi.kt" ] || fail "The Kotlin bindings were not generated."

if [ "$MODE" = fdroid ]; then
    printf '\nThe libraries and bindings are ready for: gradle assembleFdroidRelease\n'
    exit 0
fi

GRADLE_ARGS=(--no-daemon)
NDK_VERSION="$(basename "$ANDROID_NDK_HOME")"
[[ ! "$NDK_VERSION" =~ ^[0-9]+(\.[0-9]+)+$ ]] || GRADLE_ARGS+=("-PniixNdkVersion=$NDK_VERSION")

cd android
case "$MODE" in
    release)
        ./gradlew "${GRADLE_ARGS[@]}" assembleFullRelease
        printf '\nBuilt: %s\n' "$(pwd)/app/build/outputs/apk/full/release/app-full-release.apk"
        ;;
    play)
        ./gradlew "${GRADLE_ARGS[@]}" bundlePlayRelease
        printf '\nBuilt: %s\n' "$(pwd)/app/build/outputs/bundle/playRelease/app-play-release.aab"
        ;;
    *)
        ./gradlew "${GRADLE_ARGS[@]}" assembleFullDebug
        printf '\nBuilt: %s\n' "$(pwd)/app/build/outputs/apk/full/debug/app-full-debug.apk"
        ;;
esac
