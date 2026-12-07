#!/usr/bin/env bash
# The model side never builds with `human-gate` (O§9).
#
# In a workspace build, cargo unifies features: `tidy-engine`'s own tests turn `human-gate` on, so
# `cargo clippy --workspace` and `cargo test --workspace` build every crate with it, and a model
# crate that reaches a gated item still compiles there. Only an isolated build of the model crate
# shows the gate. This script runs that build, and two checks that need no build, for every crate
# in MODEL_CRATES.
#
# Every workspace crate that depends on tidy-engine must be listed below, as model or human, so a
# new crate cannot skip the checks by being left out.

set -euo pipefail

# Crates a model drives (MCP, chat).
MODEL_CRATES=(tidy-model-side tidy-chat tidy-mcp)
# Crates a human drives, which may turn `human-gate` on (the app, the CLI, `tidy approve`).
HUMAN_CRATES=(tidy-app tidy-cli tidy-approve)

cd "$(dirname "$0")/.."
fail=0
# GitHub's Windows runners name it `python`.
python=$(command -v python3 || command -v python)

# 1. Every crate that depends on tidy-engine is classified; no model crate declares the feature.
TIDY_METADATA=$(cargo metadata --locked --format-version 1 --no-deps) \
    "$python" -I - "${MODEL_CRATES[*]:-}" "${HUMAN_CRATES[*]:-}" <<'PY' || fail=1
import json, os, sys

model = set(sys.argv[1].split())
human = set(sys.argv[2].split())
meta = json.loads(os.environ["TIDY_METADATA"])
bad = []
for pkg in meta["packages"]:
    name = pkg["name"]
    engine = [d for d in pkg["dependencies"] if d["name"] == "tidy-engine"]
    if name == "tidy-engine" or not engine:
        continue
    if name not in model and name not in human:
        bad.append(f"{name} depends on tidy-engine but is in neither MODEL_CRATES nor HUMAN_CRATES")
    if name in model:
        for d in engine:
            if "human-gate" in d["features"]:
                bad.append(f"{name} turns on tidy-engine/human-gate ({d['kind'] or 'normal'} dependency)")
        for feature, parts in pkg["features"].items():
            if any("human-gate" in p for p in parts):
                bad.append(f"{name} feature {feature} turns on human-gate")
for m in model:
    if not any(p["name"] == m for p in meta["packages"]):
        bad.append(f"MODEL_CRATES names {m}, which is not in the workspace")
for line in bad:
    print(f"error: {line}", file=sys.stderr)
sys.exit(1 if bad else 0)
PY

# (`${a[@]+"${a[@]}"}`: an empty list under `set -u` in macOS's bash 3.2.)
for crate in ${MODEL_CRATES[@]+"${MODEL_CRATES[@]}"}; do
    # 2. The resolved feature graph of the crate alone has no `human-gate`.
    tree=$(cargo tree --locked -e features -i tidy-engine -p "$crate")
    if grep -q 'human-gate' <<<"$tree"; then
        echo "error: $crate builds tidy-engine with human-gate:" >&2
        echo "$tree" >&2
        fail=1
    fi
    # 3. The crate builds alone, as its users build it: tidy-engine without `human-gate`.
    cargo check --locked -p "$crate" --all-targets || fail=1
done

if [ "$fail" -ne 0 ]; then
    echo "model-side guard: FAILED" >&2
    exit 1
fi
echo "model-side guard: ok (${MODEL_CRATES[*]:-})"
