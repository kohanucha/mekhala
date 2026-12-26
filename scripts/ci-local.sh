#!/usr/bin/env bash
# Run mekhala's CI gates locally: every step of .github/workflows/pr.yml,
# plus mutants on changed lines. Keep the commands in sync with that workflow.
#
#   scripts/ci-local.sh               run every gate, in order, even after a failure
#   scripts/ci-local.sh clippy doc    run only the named gates
#
# The integration gate stops every `wrangler dev` and `workerd` process on the
# machine and uses ports 8787-8815.
gates="fmt clippy clippy-wasm doc msrv coverage deny integration mutants"

gate_fmt() { cargo fmt --all -- --check; }
gate_clippy() { cargo clippy --all-targets --all-features --locked -- -D warnings; }
gate_clippy_wasm() { cargo clippy --target wasm32-unknown-unknown --lib --all-features --locked -- -D warnings; }
gate_doc() { RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked; }
# RUSTUP_TOOLCHAIN outranks rust-toolchain.toml, as in the CI MSRV job.
gate_msrv() { RUSTUP_TOOLCHAIN=1.91.0 cargo check --all-targets --locked; }
# Stale artifacts in llvm-cov-target have reported 62% for a commit CI measured at 97%.
gate_coverage() {
  rm -rf target/llvm-cov-target &&
    cargo llvm-cov --locked --ignore-filename-regex '(cloudflare/|_test\.rs$)' \
      --fail-under-lines 95 --fail-under-regions 90 --fail-under-functions 80
}
gate_deny() { cargo deny check; }
# Always `npm ci`: an older install may lack the wrangler version test/package.json pins.
gate_integration() {
  (cd test && npm ci --no-audit --no-fund) && ./scripts/test.sh
}
gate_mutants() { ./scripts/mutants.sh; }

set -uo pipefail
cd "$(git rev-parse --show-toplevel)" || exit 1

run_gate() {
  local name=$1 log="$logs/$1.log" start=$SECONDS status=pass
  shift
  "$@" >"$log" 2>&1 || { status=FAIL; failed=1; }
  printf "%-13s %-4s %5ss  %s\n" "$name" "$status" $((SECONDS - start)) "$log"
}

selected=("$@")
for g in "${selected[@]+"${selected[@]}"}"; do
  case " $gates " in *" $g "*) ;; *) echo "unknown gate: $g (gates: $gates)" >&2; exit 2 ;; esac
done
[ ${#selected[@]} -eq 0 ] && read -r -a selected <<<"$gates"

logs=$(mktemp -d "${TMPDIR:-/tmp}/ci-local.XXXXXX")
failed=0
for g in "${selected[@]}"; do
  run_gate "$g" "gate_${g//-/_}"
done
[ $failed -eq 0 ] && echo "all gates passed" || echo "some gates FAILED"
exit $failed
