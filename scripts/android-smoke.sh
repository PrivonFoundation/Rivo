#!/usr/bin/env bash
# Installs Rivo's Android APK on the running emulator, launches it, and fails when it dies.
# Usage: scripts/android-smoke.sh <apk>
set -euo pipefail

APK="${1:?usage: android-smoke.sh <apk>}"
APP_ID="io.rivo.mobile"
ACTIVITY="$APP_ID/dev.rune.RuneActivity"

adb install -r "$APK"
adb logcat -c
adb shell am start -W -n "$ACTIVITY"

# Give Rune time to load the shared library, make the GPU device and draw a frame.
sleep 30

pid="$(adb shell pidof "$APP_ID" | tr -d '\r')"
echo "--- pid: ${pid:-none}"
adb shell dumpsys activity activities | grep -E "mResumedActivity" | head -3 || true

adb exec-out screencap -p > /tmp/rivo-screen.png || true
adb logcat -d -v threadtime > /tmp/rivo-logcat.txt
echo "--- crash-related lines ---"
grep -E "Rune|AndroidRuntime|DEBUG|libc|FATAL|rivo" /tmp/rivo-logcat.txt | tail -220 || true

if [ -z "$pid" ]; then
  echo "::error::Rivo crashed or exited after launch"
  adb shell ls -l /data/tombstones 2>/dev/null || true
  exit 1
fi

echo "Rivo is running."
