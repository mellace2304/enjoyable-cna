#!/usr/bin/env bash
# Serves the downloaded model on the GPU with an OpenAI-compatible API on port 8080.
cd "$(dirname "$0")"
# One slot on purpose: on Vulkan this model runs two long prompts at once about 4x slower than one after the other.
exec env LD_LIBRARY_PATH=models/llama.cpp models/llama.cpp/llama-server \
  -m "${MODEL:-models/Qwen3.5-4B-Q4_K_M.gguf}" --alias qwen3.5-4b \
  --host 127.0.0.1 --port "${PORT:-8080}" -ngl 99 -c 8192 -np 1 --cache-ram 0 --jinja
