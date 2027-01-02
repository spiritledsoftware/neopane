# Shared by the GUI takes: winrec's build, AeroSpace workspace restore, and
# the post-recording crop and 30 fps fill.
# shellcheck shell=bash
demo_script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

build_winrec() {
  # shellcheck disable=SC2154 # demo_repo comes from env.sh
  local winrec="$demo_repo/target/demo/winrec"
  local src="$demo_script_dir/rex/winrec.swift"
  if [ ! -x "$winrec" ] || [ "$src" -nt "$winrec" ]; then
    swiftc -O -swift-version 5 -o "$winrec" "$src" 2>/dev/null
  fi
}

# What AeroSpace shows now, so it can be shown again after the take
aero_save_workspaces() {
  aero_focused="$(aerospace list-workspaces --focused)"
  aero_visible="$(aerospace list-workspaces --monitor all --visible)"
}

# Each monitor's workspace again, the focused one last
aero_show_workspaces() {
  local ws
  for ws in $aero_visible; do
    [ "$ws" = "$aero_focused" ] || aerospace workspace "$ws" 2>/dev/null || true
  done
  aerospace workspace "$aero_focused" 2>/dev/null || true
}

# Crops OUT.vfr.mp4's title bar, fits it to 1920x996 and fills it to 30 fps
# for LENGTH seconds, written to OUT
finish_take() {
  local out="$1" length="$2" w="$3" h="$4" title="$5" color="$6"
  python3 "$demo_script_dir/crop.py" "$w" "$h" "$title" "$color" >"$out.crop"
  ffmpeg -v error -y -i "$out.vfr.mp4" \
    -vf "$(cat "$out.crop"),fps=30,tpad=stop_mode=clone:stop_duration=10" \
    -t "$length" -c:v libx264 -crf 18 -pix_fmt yuv420p "$out"
  rm -f "$out.vfr.mp4" "$out.length" "$out.crop"
}
