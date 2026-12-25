#!/usr/bin/env bash
# Run from a checkout containing v1.0.0 and the revision being evaluated.
# Only local Cargo dependencies and isolated SQLite databases are used.
set -euo pipefail
probe_dir=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$probe_dir" rev-parse --show-toplevel)
cd "$root"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
# The Cargo target lives in a private temporary directory, even on machines
# with a global target-dir setting.
run_reopen() {
    local output
    output=$(timeout 10s "$CARGO_TARGET_DIR/debug/reopen" "$1")
    echo "$output"
    test "$output" = 'phase=waiting_approval'
}
export CARGO_TARGET_DIR="$work/artifacts" CARGO_PROFILE_DEV_DEBUG=0
mkdir "$work/old"
git archive v1.0.0 Cargo.toml Cargo.lock crates apps examples/provider_probe | tar -x -C "$work/old"
for which in old current; do
    source_root="$root"
    if [ "$which" = old ]; then source_root="$work/old"; fi
    caller="$work/host-$which"
    mkdir -p "$caller/src/bin"
    cp "$probe_dir/literal.rs" "$probe_dir/reopen.rs" "$caller/src/bin/"
    cp "$source_root/Cargo.lock" "$caller/Cargo.lock"
    cat >"$caller/Cargo.toml" <<EOF
[package]
name="omega-consumer-$which"
version="0.1.0"
edition="2024"
[workspace]
[dependencies]
omega={path="$source_root/crates/omega"}
omega-sqlite={path="$source_root/crates/omega-sqlite"}
serde_json="1"
tokio={version="1",features=["rt","macros","time","sync"]}
EOF
    echo "$which — old ToolSpec literal"
    cargo build -q --offline --manifest-path "$caller/Cargo.toml" --bin literal
    cargo build -q --offline --manifest-path "$caller/Cargo.toml" --bin reopen
    echo "$which — new database and same-version reopen"
    run_reopen "$work/$which.db"
    run_reopen "$work/$which.db"
done
echo 'current — open v1.0.0 pending approval'
run_reopen "$work/old.db"
echo 'current — second approval expires while queued'
cp "$probe_dir/expiry.rs" "$caller/src/bin/"
cargo build -q --offline --manifest-path "$caller/Cargo.toml" --bin expiry
timeout 10s "$CARGO_TARGET_DIR/debug/expiry"
