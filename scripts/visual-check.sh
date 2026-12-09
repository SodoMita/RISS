#!/usr/bin/env bash
# TEMPORARY (review of PR #90): drive one launcher binary through a few
# scenes under Xvfb and screenshot each one.
#
# Usage: scripts/visual-check.sh <label> <binary> <out-dir>
#
# Scenes:
#   1. startup at 0.4 s, 1.5 s, 6 s  -- icons arrive asynchronously
#   2. a typed query                 -- search results with icons
#   3. a package change              -- one app's icon file rewritten in
#      place and a new app installed while the launcher runs, then the
#      window loses and regains focus (what coming back from an installer
#      does); RISS should pick up both without a restart.
set -u
LABEL="$1"
BIN="$2"
OUT="$3"
mkdir -p "$OUT"

FIX=/tmp/riss-visual
exec > >(tee "$OUT/$LABEL-script.log") 2>&1
APPS="$HOME/.local/share/applications"
note() { echo "::notice::visual ($LABEL): $*"; }

# ---- fixture: apps with real icon files -------------------------------
rm -rf "$FIX" && mkdir -p "$FIX/icons" "$APPS"
rm -f "$APPS"/riss-visual-*.desktop
make_icon() { # name colour letter
    convert -size 96x96 xc:none -fill "$2" -draw "roundrectangle 4,4 91,91 22,22" \
        -fill white -font DejaVu-Sans-Bold -pointsize 52 -gravity center \
        -annotate +0+2 "$3" "$FIX/icons/$1.png"
}
make_app() { # id name colour
    make_icon "$1" "$3" "${2:0:1}"
    cat > "$APPS/riss-visual-$1.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=$2
Comment=Visual check fixture
Exec=riss-visual-$1
Icon=$FIX/icons/$1.png
Categories=Utility;
EOF
}
make_app alpha "Alpha Mail" "#e64553"
make_app bravo "Bravo Browser" "#fe640b"
make_app charlie "Charlie Chat" "#40a02b"
make_app delta "Delta Draw" "#1e66f5"
make_app echo "Echo Editor" "#8839ef"
make_app foxtrot "Foxtrot Files" "#179299"
make_app golf "Golf Games" "#df8e1d"
make_app hotel "Hotel Hub" "#ea76cb"
# One icon that does not exist: the letter placeholder must stay.
cat > "$APPS/riss-visual-india.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=India Image
Exec=riss-visual-india
Icon=$FIX/icons/does-not-exist.png
EOF

export RISS_DATA_DIR="$FIX/data"
mkdir -p "$RISS_DATA_DIR"
cat > "$RISS_DATA_DIR/history.json" <<'EOF'
{
  "favorites": ["riss-visual-alpha", "riss-visual-bravo", "riss-visual-delta", "riss-visual-echo", "riss-visual-india"],
  "launch_counts": {
    "riss-visual-alpha": 9, "riss-visual-bravo": 8, "riss-visual-charlie": 7,
    "riss-visual-delta": 6, "riss-visual-echo": 5, "riss-visual-foxtrot": 4,
    "riss-visual-golf": 3, "riss-visual-india": 2
  }
}
EOF

# ---- session ----------------------------------------------------------
Xvfb :77 -screen 0 1024x768x24 >/dev/null 2>&1 &
XVFB=$!
export DISPLAY=:77
sleep 1
shot() { import -display :77 -window root "$OUT/$LABEL-$1.png" 2>/dev/null; note "shot $1"; }

"$BIN" > "$OUT/$LABEL.log" 2>&1 &
APP=$!
sleep 0.4; shot 1-startup-0.4s
sleep 1.1; shot 2-startup-1.5s
sleep 4.5; shot 3-startup-6s

echo "all windows of pid: $(xdotool search --pid "$APP" | tr '\n' ' ')"
WIN=$(xdotool search --onlyvisible --pid "$APP" | tail -1)
[ -n "$WIN" ] || WIN=$(xdotool search --pid "$APP" | tail -1)
note "window id: ${WIN:-none}; geometry: $(xdotool getwindowgeometry "$WIN" | tr '\n' ' ')"
echo "focus before: $(xdotool getwindowfocus)"
# Keys go to the focused window; Xvfb starts in PointerRoot mode, so both
# put the pointer over the window and focus it explicitly.
xdotool mousemove --sync 200 300
timeout 5 xdotool windowfocus "$WIN"; echo "windowfocus exit $?"
sleep 0.5
echo "focus after: $(xdotool getwindowfocus)"
xev -id "$WIN" -event keyboard -event focus -event mouse > "$OUT/$LABEL-xev.log" 2>&1 &
XEV=$!
sleep 0.5
# egui's search field takes keys once it has keyboard focus: click it.
xdotool mousemove --sync 150 500 click 1
sleep 0.5
xdotool type --delay 120 "e"
sleep 1.5; shot 4-query-e
xdotool key --clearmodifiers ctrl+a BackSpace
sleep 0.5
# Does a click land? The star of the second row toggles a favorite.
xdotool mousemove --sync 334 103 click 1
sleep 1; shot 4b-click-star

# ---- package change while running --------------------------------------
sudo strace -f -tt -e trace=openat,getdents64 -p "$APP" -o "$OUT/$LABEL-strace.log" &
STRACE=$!
sleep 1
# Delta is updated: same icon path, new picture, desktop file rewritten in
# place (directory mtime unchanged). Zulu is newly installed.
make_icon delta "#d20f39" "D"
touch "$APPS/riss-visual-delta.desktop"
sed -i 's/^Name=Delta Draw$/Name=Delta Draw 2/' "$APPS/riss-visual-delta.desktop"
make_app zulu "Zulu Zoom" "#04a5e5"
sleep 1
# Focus away and back: a FocusOut/FocusIn pair, as when the user returns
# from an installer.
ROOT=$(xwininfo -root | awk '/Window id:/ {print $4}')
timeout 5 xdotool windowfocus "$ROOT"; echo "focus root exit $?; focus now $(xdotool getwindowfocus)"
sleep 0.5
timeout 5 xdotool windowfocus "$WIN"; echo "focus back exit $?; focus now $(xdotool getwindowfocus)"
sleep 3
sudo kill "$STRACE" 2>/dev/null
sleep 0.5
sudo chmod a+r "$OUT/$LABEL-strace.log"
echo "strace: lines $(wc -l < "$OUT/$LABEL-strace.log"), applications dirs opened $(grep -c 'share/applications' "$OUT/$LABEL-strace.log"), delta.png opened $(grep -c 'delta.png' "$OUT/$LABEL-strace.log")"
grep -E "share/applications\"|delta.png" "$OUT/$LABEL-strace.log" | head -8
xdotool mousemove --sync 150 500 click 1
xdotool key --clearmodifiers ctrl+a BackSpace
sleep 1; shot 5-after-change-home
xdotool type --delay 120 "zulu"
sleep 1.5; shot 6-after-change-query-zulu
xdotool key --clearmodifiers ctrl+a BackSpace
xdotool type --delay 120 "delta"
sleep 1.5; shot 7-after-change-query-delta
# Force a repaint: if this frame differs from the last one, state changed
# but the window did not repaint by itself.
xdotool windowsize --sync "$WIN" 420 560; sleep 1.5; shot 8-after-resize
kill "$XEV" 2>/dev/null
grep -cE "KeyPress|FocusIn|FocusOut|ButtonPress" "$OUT/$LABEL-xev.log" | sed 's/^/xev events: /'

kill "$APP" 2>/dev/null; sleep 1; kill -9 "$APP" 2>/dev/null
kill "$XVFB" 2>/dev/null
rm -f "$APPS"/riss-visual-*.desktop
note "done"
