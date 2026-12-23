#!/bin/bash
# native-canary.sh RENIUM DEPLOYMENT DIRECTORY
# Probes the Mac Studio executable of a deployment, such as version-f891e49622e14d32, without starting it.
set -euo pipefail
renium=$1 deployment=$2 directory=$3
mkdir -p "$directory"
archive=$directory/RobloxStudioApp.zip
trap 'rm -rf "$archive" "$directory/RobloxStudio.app"' EXIT
curl -fsS --retry 5 --retry-all-errors -o "$archive" "https://setup.rbxcdn.com/mac/arm64/$deployment-RobloxStudioApp.zip"
unzip -q -o "$archive" 'RobloxStudio.app/Contents/Info.plist' 'RobloxStudio.app/Contents/MacOS/RobloxStudio' 'RobloxStudio.app/Contents/Frameworks/Qt*' -d "$directory"
"$renium" native-probe --studio "$directory/RobloxStudio.app/Contents/MacOS/RobloxStudio" > probes.json
summary=$(jq -r --arg deployment "$deployment" '
  "Mac Studio \(.build) (\($deployment))", "", "| Operation | Verdict | Reason |", "| --- | --- | --- |",
  (.operations[] | "| \(.operation) | \(.verdict) | \(.reason | gsub("[\r\n|]"; " ")) |")' probes.json)
echo "$summary" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
jq -e 'all(.operations[]; .verdict != "degraded")' probes.json > /dev/null
