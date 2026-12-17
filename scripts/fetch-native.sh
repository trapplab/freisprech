#!/usr/bin/env bash
# Downloads the Foundry Local runtime plus matching ONNX Runtime / GenAI into native/, and
# the static sherpa-onnx libraries into native/sherpa/ (used by the release build via
# SHERPA_ONNX_ARCHIVE_DIR, so the build doesn't fetch an unchecked archive itself).
# Keep FOUNDRY in step with foundry-local-sdk in Cargo.toml; ORT and GENAI come from that
# crate's deps_versions.json; SHERPA must equal sherpa-onnx in Cargo.toml.
# Windows counterpart: fetch-native.ps1, keep the versions in sync.
set -euo pipefail

FOUNDRY=2.5.0
ORT=1.32.0
GENAI=0.20.0
SHERPA=2.0.4
SHERPA_ARCHIVE=sherpa-onnx-v$SHERPA-linux-x64-static-lib.tar.bz2
SHERPA_SHA256=26b2dcc7d07885bf3d0662c656bd6f8bdd24f83dad024fead68b1571aba052ed
RID=${RID:-linux-x64}

DIR="$(cd "$(dirname "$0")/.." && pwd)/native"
NUGET=https://api.nuget.org/v3-flatcontainer

fetch() { # <package id> <version>
  local tmp
  tmp=$(mktemp)
  echo "Downloading $1 $2 …"
  curl -fsSL -o "$tmp" "$NUGET/$1/$2/$1.$2.nupkg"
  unzip -o -q -j "$tmp" "runtimes/$RID/native/*" -d "$DIR"
  rm -f "$tmp"
}

rm -rf "$DIR"
mkdir -p "$DIR"
fetch microsoft.ai.foundry.local.runtime "$FOUNDRY"
fetch microsoft.ml.onnxruntime "$ORT"
fetch microsoft.ml.onnxruntimegenai.foundry "$GENAI"

echo "Downloading $SHERPA_ARCHIVE …"
mkdir -p "$DIR/sherpa"
curl -fsSL -o "$DIR/sherpa/$SHERPA_ARCHIVE" \
  "https://github.com/k2-fsa/sherpa-onnx/releases/download/v$SHERPA/$SHERPA_ARCHIVE"
echo "$SHERPA_SHA256  $DIR/sherpa/$SHERPA_ARCHIVE" | sha256sum -c --quiet \
  || { rm -f "$DIR/sherpa/$SHERPA_ARCHIVE"; echo "Checksum mismatch: $SHERPA_ARCHIVE" >&2; exit 1; }
ls -l "$DIR"
