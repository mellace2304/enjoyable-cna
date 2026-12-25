#!/usr/bin/env bash
# Builds the engine and, with --model, downloads a local model server plus Qwen3.5-4B (about 2.7 GB).
set -euo pipefail
cd "$(dirname "$0")"
export RUSTUP_HOME="$PWD/.toolchain/rustup" CARGO_HOME="$PWD/.toolchain/cargo"
if [ ! -x "$CARGO_HOME/bin/cargo" ]; then   # Rust stays inside this folder
  mkdir -p .toolchain
  curl -sSf https://sh.rustup.rs -o .toolchain/rustup-init.sh
  sh .toolchain/rustup-init.sh -y --no-modify-path --profile minimal
fi
export PATH="$CARGO_HOME/bin:$PATH"
(cd engine && cargo build --release -p cna-harness)
if [ "${1:-}" = "--model" ]; then
  mkdir -p models/llama.cpp
  curl -fL https://github.com/ggml-org/llama.cpp/releases/download/b13708/llama-b13708-bin-ubuntu-vulkan-x64.tar.gz | tar xz -C models/llama.cpp --strip-components=1
  curl -fL -C - -o models/Qwen3.5-4B-Q4_K_M.gguf https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/resolve/main/Qwen3.5-4B-Q4_K_M.gguf
fi
echo "Done. Start the model with ./run-local-model.sh, then the game with: python3 -m staff"
