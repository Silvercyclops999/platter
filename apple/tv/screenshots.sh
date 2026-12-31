#!/bin/bash
# Screenshots of every screen in the tvOS simulator, with the made-up demo
# music (never a real library). Usage: screenshots.sh <Platter.app> <out dir>
set -euo pipefail
app="$1"
out="$2"
mkdir -p "$out"

runtime=$(xcrun simctl list runtimes -j | python3 -c '
import json, sys
r = [x for x in json.load(sys.stdin)["runtimes"] if x.get("platform") == "tvOS" and x.get("isAvailable")]
print(r[-1]["identifier"] if r else "")')
if [ -z "$runtime" ]; then
  echo "No tvOS simulator here."
  exit 1
fi
device=$(xcrun simctl list devicetypes -j | python3 -c '
import json, sys
names = [x for x in json.load(sys.stdin)["devicetypes"] if x["name"].startswith("Apple TV")]
best = [x for x in names if "1080p" in x["name"]] or [x for x in names if "4K" in x["name"]] or names
print(best[-1]["identifier"])')
echo "runtime $runtime, device $device"

udid=$(xcrun simctl create "Platter TV" "$device" "$runtime")
xcrun simctl boot "$udid"
xcrun simctl bootstatus "$udid" -b
xcrun simctl install "$udid" "$app"

for screen in signIn home library album artist search settings nowPlaying noLyrics; do
  xcrun simctl launch --terminate-running-process "$udid" com.silvercyclops999.platter \
    -PlatterDemo YES -PlatterScreen "$screen"
  sleep 8
  xcrun simctl io "$udid" screenshot "$out/$screen.png"
  echo "took $screen"
done
xcrun simctl shutdown "$udid" || true
xcrun simctl delete "$udid" || true
