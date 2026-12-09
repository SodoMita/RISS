#!/usr/bin/env bash
# TEMPORARY (review of PR #90): screenshot one launcher binary under Xvfb.
# Usage: scripts/visual-check.sh <label> <binary> <out-dir> <empty-y>
#   <empty-y>: a y inside the empty result area, for the swipe-up gesture.
set -u
LABEL="$1"; BIN="$2"; OUT="$3"; EMPTY_Y="$4"
mkdir -p "$OUT"
FIX=/tmp/riss-visual
APPS="$HOME/.local/share/applications"
note() { echo "::notice::visual ($LABEL): $*"; }
rm -rf "$FIX" && mkdir -p "$FIX/icons" "$APPS"
rm -f "$APPS"/riss-visual-*.desktop
make_app() { # id name colour
    convert -size 96x96 xc:none -fill "$3" -draw "roundrectangle 4,4 91,91 22,22" \
        -fill white -font DejaVu-Sans-Bold -pointsize 52 -gravity center \
        -annotate +0+2 "${2:0:1}" "$FIX/icons/$1.png"
    printf '[Desktop Entry]\nType=Application\nName=%s\nComment=Visual check fixture\nExec=riss-visual-%s\nIcon=%s\nCategories=Utility;\n' \
        "$2" "$1" "$FIX/icons/$1.png" > "$APPS/riss-visual-$1.desktop"
}
make_app alpha "Alpha Mail" "#e64553"
make_app bravo "Bravo Browser" "#fe640b"
make_app charlie "Charlie Chat" "#40a02b"
make_app delta "Delta Draw" "#1e66f5"
make_app echo "Echo Editor" "#8839ef"
make_app foxtrot "Foxtrot Files" "#179299"
make_app golf "Golf Games" "#df8e1d"
make_app hotel "Hotel Hub" "#ea76cb"
export RISS_DATA_DIR="$FIX/data"
mkdir -p "$RISS_DATA_DIR"
cat > "$RISS_DATA_DIR/history.json" <<'EOF'
{
  "favorites": ["riss-visual-alpha", "riss-visual-bravo", "riss-visual-delta"],
  "launch_counts": { "riss-visual-charlie": 7, "riss-visual-echo": 5, "riss-visual-golf": 3 }
}
EOF
Xvfb :77 -screen 0 1024x768x24 >/dev/null 2>&1 &
sleep 1
export DISPLAY=:77
shot() { sleep 1.2; import -display :77 -window root "$OUT/$LABEL-$1.png" 2>/dev/null; note "shot $1"; }
"$BIN" > "$OUT/$LABEL.log" 2>&1 &
APP=$!
sleep 4; shot 1-history
WIN=$(xdotool search --onlyvisible --pid "$APP" | tail -1)
note "geometry: $(xdotool getwindowgeometry "$WIN" | tr '\n' ' ')"
xdotool mousemove --sync 200 300
timeout 5 xdotool windowfocus "$WIN"
sleep 0.5
xdotool mousemove --sync 150 500 click 1
sleep 0.5
xdotool type --delay 120 "e"; shot 2-query-e
xdotool key --clearmodifiers ctrl+a BackSpace; sleep 0.3
xdotool type --delay 120 "fo"; shot 3-query-fo
xdotool key --clearmodifiers ctrl+a BackSpace; sleep 0.3
xdotool type --delay 120 "qwx"; shot 4-query-no-match
xdotool key --clearmodifiers ctrl+a BackSpace; sleep 0.8
xdotool mousemove --sync 200 "$EMPTY_Y" mousedown 1
for d in 10 25 45 70 95; do sleep 0.05; xdotool mousemove 200 $((EMPTY_Y - d)); done
sleep 0.1; xdotool mouseup 1
shot 5-all-apps
kill "$APP" 2>/dev/null
