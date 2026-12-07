#!/bin/bash
# Runs the harness from a checkout on the test machine. Usage: run-job.sh <results-name> [harness options...]
# Expects, next to the checkout (override with the variables): the built core, a Pi install and a copy of the
# Herdr Pi integration. See README.md for how to prepare them.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
base="${HARNESS_BASE:-$(cd "$here/../../.." && pwd)}"
name="$1"
shift
exec node "$here/harness.mjs" \
  --core "${HARNESS_CORE:-$base/src/target/debug/herdr-core}" \
  --pi-cli "${HARNESS_PI_CLI:-$base/pi/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js}" \
  --integration "${HARNESS_INTEGRATION:-$base/integration/herdr-orchestration}" \
  ${HARNESS_STEREO:+--stereo "$HARNESS_STEREO"} \
  ${HARNESS_PASTE:+--paste "$HARNESS_PASTE"} \
  --work "${HARNESS_WORK:-/var/tmp/ch2247}" \
  --out "${HARNESS_OUT:-$base/results}/$name" \
  "$@"
