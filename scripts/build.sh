#!/bin/bash
set -e

# 1. Ensure Cargo is in PATH
export PATH="$HOME/.cargo/bin:$PATH"

# 2. Ensure Rust is installed
if ! command -v cargo &> /dev/null
then
    echo "Rust/Cargo not found, installing..."
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    source "$HOME/.cargo/env"
fi

# 3. Add Wasm target
rustup target add wasm32-unknown-unknown

# 4. Use the pinned worker-build. The workflows key their cache on this file,
# so changing the version here is all an upgrade needs.
WORKER_BUILD_VERSION="0.8.1"
if [ "$(worker-build --version 2>/dev/null)" != "$WORKER_BUILD_VERSION" ]
then
    echo "installing worker-build $WORKER_BUILD_VERSION..."
    cargo install worker-build --version "$WORKER_BUILD_VERSION" --locked --force
fi

# 5. Run the build
worker-build --release
