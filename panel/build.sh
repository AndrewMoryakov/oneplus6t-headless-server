#!/bin/sh
# Builds the whole panel into one static binary: the phone-side agent first,
# then the server with that agent inside it.
#   ./build.sh            for this machine (x86_64) and an aarch64 phone
set -eu
cd "$(dirname "$0")"
phone=${PHONE_TARGET:-aarch64-unknown-linux-musl}
host=${HOST_TARGET:-x86_64-unknown-linux-musl}
cargo build --release -p phone-panel-agent --target "$phone"
AGENT_BIN="$PWD/target/$phone/release/phone-panel-agent" \
    cargo build --release -p phone-panel --target "$host"
echo "built target/$host/release/phone-panel"
