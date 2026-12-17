#!/usr/bin/env bash
# Downloads the Foundry Local runtime plus matching ONNX Runtime / GenAI into native/.
# Keep FOUNDRY in step with foundry-local-sdk in Cargo.toml; ORT and GENAI come from that
# crate's deps_versions.json. Windows counterpart: fetch-native.ps1, keep the versions in sync.
set -euo pipefail

FOUNDRY=2.5.0
ORT=1.32.0
GENAI=0.20.0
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
ls -l "$DIR"
