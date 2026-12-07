#!/bin/bash
# Prepares the stand of the App tree test on a test machine (ZinPC: WSL for the Core and Pi, Windows for the App).
# Usage: setup.sh <stand dir in WSL> <app dir on a Windows mount>   (see README.md; every version below is overridable)
#
# Builds nothing from the user's live state: the Core comes from this checkout, the App is the released build, the
# Pi packages are fresh checkouts. Run it from a job (start-job.sh); the Core build and the installs take a few minutes.
set -euo pipefail

stand=${1:?stand directory in WSL, for example /home/user/dev/lpt2251}
appdir=${2:?directory on a Windows mount for the released App, for example /mnt/c/Users/user/dev/lpt2251/app}
here=$(cd "$(dirname "$0")" && pwd)
core_checkout=$(cd "$here/../../.." && pwd)

APP_TAG=${APP_TAG:-fork-0.1.20-188}                 # herdr-app release with the ownership fix of LPT-2318 and the GUI v2 continue prompt of LPT-2249 (07a981a1)
APP_REPO=${APP_REPO:-alexshpunt/herdr-app}
STEREO_REPO=${STEREO_REPO:-https://github.com/alexshpunt/pi-stereo-view.git}
STEREO_REF=${STEREO_REF:-006e4d66}                  # pi-stereo-view develop: GUI v2 recovery (LPT-2250) and its recovery flag (LPT-2249)
PASTE_REPO=${PASTE_REPO:-https://github.com/alexshpunt/pi-agent-paste.git}
IDE_REPO=${IDE_REPO:-https://github.com/alexshpunt/pi-agent-ide.git}
PASTE_REF=${PASTE_REF:-db69da2}
IDE_REF=${IDE_REF:-dc296197}                        # pi-agent-herdr (subagent, stop notices) lives in the IDE monorepo
PI_VERSION=${PI_VERSION:-1.8.0}

mkdir -p "$stand/bin" "$stand/run" "$appdir"

# 1. The Core of this checkout.
(cd "$core_checkout" && git submodule update --init --depth 1 vendor/ghostty && cargo build --locked -p herdr-core)
cp "$core_checkout/target/debug/herdr-core" "$stand/bin/herdr-core"
"$stand/bin/herdr-core" --version

# 2. The released App, verified against the checksum of the release.
if [ ! -x "$appdir/herdr-app/herdr-app.exe" ]; then
  tmp=$(mktemp -d)
  base="https://github.com/$APP_REPO/releases/download/$APP_TAG"
  curl -fsSL -o "$tmp/app.tar.gz" "$base/herdr-app-windows-x86_64.tar.gz"
  curl -fsSL -o "$tmp/app.sha256" "$base/herdr-app-windows-x86_64.tar.gz.sha256"
  expected=$(cut -d' ' -f1 "$tmp/app.sha256")
  echo "$expected  $tmp/app.tar.gz" | sha256sum --check --status
  tar -xzf "$tmp/app.tar.gz" -C "$appdir"
  rm -rf "$tmp"
fi
echo "App: $("$appdir/herdr-app/herdr-app.exe" --version </dev/null)"

# 3. Pi from npm, and the extensions the user's Pi runs for Herdr: GUI v2 (Stereo View with its composer) and the IDE
#    with pi-agent-herdr. The App installs its own Herdr Pi integration into the agent dir when it connects.
checkout() { # <dir> <repo> <ref>
  if [ ! -d "$1/.git" ] && [ ! -f "$1/.git" ]; then git clone -q "$2" "$1"; fi
  git -C "$1" fetch -q origin
  git -C "$1" checkout -q --detach "$3"
}
mkdir -p "$stand/pi-dist"
(cd "$stand/pi-dist" && { [ -f package.json ] || npm init -y >/dev/null; } && npm install --no-audit --no-fund "@earendil-works/pi-coding-agent@$PI_VERSION")
checkout "$stand/stereo" "$STEREO_REPO" "$STEREO_REF"
checkout "$stand/paste" "$PASTE_REPO" "$PASTE_REF"
checkout "$stand/ide" "$IDE_REPO" "$IDE_REF"
(cd "$stand/stereo" && npm ci --no-audit --no-fund)
(cd "$stand/paste" && npm ci --no-audit --no-fund)
(cd "$stand/ide" && pnpm install --frozen-lockfile)

# 4. The Herdr Pi integration of the same release, for the headless harness (harness.mjs), which has no App to install it.
rm -rf "$stand/integration/herdr-orchestration"
mkdir -p "$stand/integration" "$stand/herdr-app-src"
git clone -q --filter=blob:none --no-checkout "https://github.com/$APP_REPO.git" "$stand/herdr-app-src" 2>/dev/null || true
git -C "$stand/herdr-app-src" fetch -q origin "refs/tags/$APP_TAG:refs/tags/$APP_TAG"
git -C "$stand/herdr-app-src" checkout -q --detach "$APP_TAG" -- integrations/orchestration
cp -r "$stand/herdr-app-src/integrations/orchestration" "$stand/integration/herdr-orchestration"
rm -rf "$stand/integration/herdr-orchestration/node_modules" "$stand/integration/herdr-orchestration/test"

echo "Stand ready in $stand"
for dir in stereo paste ide; do echo "$dir: $(git -C "$stand/$dir" rev-parse --short HEAD)"; done
