#!/usr/bin/env bash
# Run from a checkout containing v1.0.0 and the revision being evaluated.
# Keep the old SDK in memory and pass its public Session snapshot to the new store.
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
    output=$(timeout 10s "$CARGO_TARGET_DIR/debug/reopen" "$@")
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
[features]
legacy=[]
[dependencies]
omega={path="$source_root/crates/omega"}
serde_json="1"
tokio={version="1",features=["rt","macros","time","sync"]}
EOF
    if [ "$which" = current ]; then
        echo "omega-jsonl={path=\"$source_root/crates/omega-jsonl\"}" >>"$caller/Cargo.toml"
    fi
    echo "$which — old ToolSpec literal"
    cargo build -q --offline --manifest-path "$caller/Cargo.toml" --bin literal
    if [ "$which" = old ]; then
        cargo build -q --offline --manifest-path "$caller/Cargo.toml" --bin reopen --features legacy
        echo 'v1.0.0 — export a pending approval with the public Session API'
        run_reopen "$work/approval.json"
    else
        cargo build -q --offline --manifest-path "$caller/Cargo.toml" --bin reopen
        echo 'current — new JSONL session and same-version reopen'
        run_reopen "$work/sessions"
        run_reopen "$work/sessions"
        echo 'current — persist and reopen the v1.0.0 approval'
        run_reopen "$work/imported" "$work/approval.json"
        run_reopen "$work/imported"
    fi
done
echo 'current — second approval expires while queued'
cp "$probe_dir/expiry.rs" "$caller/src/bin/"
cargo build -q --offline --manifest-path "$caller/Cargo.toml" --bin expiry
timeout 10s "$CARGO_TARGET_DIR/debug/expiry"
