#!/usr/bin/env bash
# Runs every example binary and checks how it ends, so an example that stops
# compiling is not the only way one can rot. Expects `cargo build --examples`
# to have run. Binaries are signalled directly: `kill` on `cargo run` does not
# reach the example.
set -euo pipefail
cd "$(dirname "$0")/.."

dir="${CARGO_TARGET_DIR:-target}/debug/examples"

# name, expected exit status, and how it ends: "self" ends on its own,
# "sigint" serves until Ctrl-C.
examples=(
  "basic 0 self"
  "error_log 1 self"       # a component returns an error on purpose
  "fn 0 self"
  "nested 0 self"
  "nested_errors 0 self"
  "shutdown_timeouts 0 self"
  "signals 0 self"
  "staged_shutdown 0 self"
  "comprehensive 0 sigint"
  "multi_service 0 sigint"
)

listed=$(printf '%s\n' "${examples[@]}" | cut -d' ' -f1 | sort)
present=$(find crates/mad/examples -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort)
if [ "$listed" != "$present" ]; then
  echo "examples on disk and in $0 differ:"
  diff <(echo "$listed") <(echo "$present") || true
  exit 1
fi

# The examples trap SIGTERM through notmad, so a plain timeout's SIGTERM only
# starts their shutdown; -k kills one whose shutdown hangs, so it is reported
# here instead of stalling the step.
bounded=(timeout -k 5 15)

failed=0
out=$(mktemp)
trap 'rm -f "$out"' EXIT
for entry in "${examples[@]}"; do
  read -r name want mode <<<"$entry"
  if [ "$mode" = sigint ]; then
    # --preserve-status: report the example's exit, not timeout's 124. An
    # example that ends before the 2 s SIGINT passes without exercising it.
    timeout --preserve-status -s INT 2 "${bounded[@]}" "$dir/$name" >"$out" 2>&1 && got=0 || got=$?
  else
    "${bounded[@]}" "$dir/$name" >"$out" 2>&1 && got=0 || got=$?
  fi
  if [ "$got" = "$want" ]; then
    echo "ok   $name (exit $got)"
  else
    echo "FAIL $name: exit $got, want $want; last output:"
    tail -n 20 "$out" | sed 's/^/     /'
    failed=1
  fi
done
exit "$failed"
