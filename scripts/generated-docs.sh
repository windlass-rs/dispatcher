#!/usr/bin/env bash
# Regenerates docs/generated/ (windlass-docs: action schema export, CLI tree,
# file schemas and Starlight-ready Markdown) for the apps built on the
# Windlass kernel and for the kernel's own actions:
#
#   docs/generated/notes/     `notes docs export` (examples/notes)
#   docs/generated/quarry/    `quarry docs export`
#   docs/generated/capstan/   `capstan docs export`
#   docs/generated/windlass/  approval.* and policy.* (windlass-docs example)
#
# Dispatcher's reference stays in site/generated/ (scripts/docs-export.sh).
#
# --check: regenerate, then fail if the committed copy differs (CI, `fmt`
# job). The fix is to run this script and commit the result.
set -euo pipefail
cd "$(dirname "$0")/.."

check=false
case "${1:-}" in
  --check) check=true ;;
  "") ;;
  *) echo "usage: $0 [--check]" >&2; exit 2 ;;
esac

# Build first, in the caller's environment (so the build is cargo's usual,
# cached one), then run the exports with HOME and the apps' paths in a
# scratch directory: each export builds its app's registry in-process, and
# must not touch the user's config, audit log or keychain.
cargo build --quiet --locked -p windlass-example-notes --bin notes -p quarry-cli --bin quarry \
  -p capstan-cli --bin capstan
cargo build --quiet --locked -p windlass-docs --example kernel-reference
bin="${CARGO_TARGET_DIR:-target}/debug"

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
isolated() {
  env -u QUARRY_WORKSPACE -u KUBECONFIG HOME="$scratch" XDG_CONFIG_HOME="$scratch/config" \
    XDG_STATE_HOME="$scratch/state" \
    NOTES_AUDIT_LOG="$scratch/notes-audit.jsonl" NOTES_POLICY_FILE="$scratch/notes-policy.toml" \
    QUARRY_AUDIT_LOG="$scratch/quarry-audit.jsonl" QUARRY_POLICY_FILE="$scratch/quarry-policy.toml" \
    QUARRY_SECRETS=memory \
    CAPSTAN_AUDIT_LOG="$scratch/capstan-audit.jsonl" CAPSTAN_POLICY_FILE="$scratch/capstan-policy.toml" \
    CAPSTAN_CONFIG="$scratch/capstan.toml" "$@"
}

out=docs/generated
rm -rf "$out/notes" "$out/quarry" "$out/capstan" "$out/windlass"
isolated "$bin/notes" docs export --out "$out/notes"
isolated "$bin/quarry" docs export --out "$out/quarry"
isolated "$bin/capstan" docs export --out "$out/capstan"
isolated "$bin/examples/kernel-reference" "$out/windlass"

if $check; then
  if ! git diff --exit-code --stat -- "$out" || [ -n "$(git status --porcelain -- "$out")" ]; then
    git status --porcelain -- "$out"
    echo "::error title=Generated docs are stale::docs/generated/ no longer matches the code (an action, CLI flag or file schema changed). Run scripts/generated-docs.sh and commit the result."
    exit 1
  fi
fi
