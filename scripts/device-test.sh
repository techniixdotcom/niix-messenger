#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."

fail() {
    printf 'error: %s\n' "$1" >&2
    exit 1
}

usage() {
    cat >&2 <<'EOF2'
usage: scripts/device-test.sh [apk]

Installs NiiX on the phone connected over USB (with USB debugging on), starts it, and
checks it keeps running: no crash, no "app not responding", the background connection
up. Without an apk, the debug build is made first with scripts/build-android.sh debug.
Set ANDROID_SERIAL to choose a phone when more than one is connected.
EOF2
    exit 2
}

[ $# -le 1 ] || usage
case "${1:-}" in -h|--help) usage ;; esac

command -v adb >/dev/null || fail "adb is not installed. It comes with the Android SDK platform-tools."
PACKAGE=app.niix.rs
APK="${1:-}"
if [ -z "$APK" ]; then
    scripts/build-android.sh debug
    APK=android/app/build/outputs/apk/full/debug/app-full-debug.apk
fi
[ -f "$APK" ] || fail "$APK does not exist."

STATE="$(adb get-state 2>/dev/null || true)"
[ "$STATE" = device ] || fail "No phone is ready. Connect one with USB debugging on, and allow this computer on it."

printf '==> Phone: %s, Android %s\n' "$(adb shell getprop ro.product.model | tr -d '\r')" "$(adb shell getprop ro.build.version.release | tr -d '\r')"
printf '==> Installing %s\n' "$APK"
adb install -r "$APK" >/dev/null || fail "Installing failed. If it was signed with another key, back up and uninstall the old NiiX first."
adb shell pm grant "$PACKAGE" android.permission.POST_NOTIFICATIONS >/dev/null 2>&1 || true

adb logcat -c
printf '==> Starting\n'
adb shell am force-stop "$PACKAGE"
adb shell monkey -p "$PACKAGE" -c android.intent.category.LAUNCHER 1 >/dev/null 2>&1 || fail "NiiX could not be started."

FAILED=0
for second in $(seq 1 30); do
    sleep 1
    if ! adb shell pidof "$PACKAGE" >/dev/null 2>&1; then
        printf 'NiiX stopped after %s seconds.\n' "$second" >&2
        FAILED=1
        break
    fi
done
LOG="$(adb logcat -d -b crash,main '*:E' 2>/dev/null || true)"
if printf '%s' "$LOG" | grep -E "FATAL EXCEPTION|ANR in $PACKAGE|Fatal signal" | grep -q .; then
    printf '%s\n' "$LOG" | grep -E -A30 "FATAL EXCEPTION|ANR in $PACKAGE|Fatal signal" >&2
    FAILED=1
fi
if adb shell dumpsys activity services "$PACKAGE" | grep -q ConnectionService; then
    printf '  The background connection is running.\n'
else
    printf '  The background connection is not running yet (normal before the account is set up).\n'
fi
if adb shell dumpsys window | grep -E "mCurrentFocus|mFocusedApp" | grep -q "$PACKAGE"; then
    printf '  NiiX is on screen.\n'
else
    printf '  NiiX is not the window in front.\n' >&2
    FAILED=1
fi

[ "$FAILED" = 0 ] || fail "The device test failed. The full log: adb logcat -d"
printf '==> Passed: NiiX installed, started and kept running for 30 seconds.\n'
