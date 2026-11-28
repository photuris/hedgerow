#!/usr/bin/env bash
# Captures docs/screenshot.png: Hedgerow in UI-test mode (demo radio, in-memory store) on a
# private Xvfb display and session bus, so no real radio, data, or desktop session is touched.
# Renders at scale 2 for a sharp 2400x1600 image of the 1200x800 window, in the current
# Omarchy theme. Needs Xvfb (xorg-server-xvfb) and magick; oxipng is used when present.
# Usage: scripts/screenshot.sh [start-view] [out.png]   (default: thread:channel:0)
set -euo pipefail

cd "$(dirname "$0")/.."

view="${1:-thread:channel:0}"
out="${2:-docs/screenshot.png}"
tmp=$(mktemp -d)
cleanup() {
    if [[ -n "${app:-}" ]]; then
        kill -TERM -- "-$app" 2>/dev/null || true
        wait "$app" 2>/dev/null || true
    fi
    if [[ -n "${xvfb:-}" ]]; then
        kill -TERM "$xvfb" 2>/dev/null || true
        wait "$xvfb" 2>/dev/null || true
    fi
    rm -rf "$tmp"
}
trap cleanup EXIT

if [[ -z "${HEDGEROW_BIN:-}" ]]; then
    cargo build -p hedgerow-gui
    HEDGEROW_BIN=target/debug/hedgerow
fi

Xvfb -displayfd 3 -screen 0 2400x1600x24 -nolisten tcp 3>"$tmp/display" 2>/dev/null &
xvfb=$!

until [[ -s "$tmp/display" ]]; do sleep 0.1; done

display=":$(cat "$tmp/display")"

setsid env -u WAYLAND_DISPLAY -u HYPRLAND_INSTANCE_SIGNATURE -u SWAYSOCK \
    DISPLAY="$display" GPUI_X11_SCALE_FACTOR=2 XDG_CURRENT_DESKTOP=Hyprland \
    VK_ICD_FILENAMES= LIBGL_ALWAYS_SOFTWARE=1 NO_COLOR=1 RUST_LOG=info \
    HEDGEROW_UI_TEST=1 HEDGEROW_EXIT_AFTER_MS=9000 HEDGEROW_START_VIEW="$view" \
    dbus-run-session -- "$HEDGEROW_BIN" >"$tmp/log" 2>&1 &
app=$!

# Wait for the first frame, then give the demo radio's messages time to arrive.
for _ in $(seq 120); do
    if grep -q -E 'first frame$' "$tmp/log" 2>/dev/null; then
        break
    fi
    if ! kill -0 "$app" 2>/dev/null; then
        cat "$tmp/log" >&2
        exit 1
    fi
    sleep 0.1
done
if ! grep -q -E 'first frame$' "$tmp/log" 2>/dev/null; then
    echo "screenshot.sh: app did not log 'first frame'" >&2
    cat "$tmp/log" >&2
    exit 1
fi
sleep 2
DISPLAY="$display" magick import -window root "$out"

if ! wait "$app"; then
    cat "$tmp/log" >&2
    exit 1
fi

if command -v oxipng >/dev/null; then
    oxipng -o 4 --strip safe -q "$out"
fi

echo "wrote $out"
