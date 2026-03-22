# ctx-preview

Selected implementation slices from a larger internal tool called `ctx`.

This repo is meant to show the architecture and the hot-path work, not to be the full operational source tree. The private repo contains the live CLI, SQLite runtime, shell integration, and workshop-specific wiring. This preview keeps only the parts that tell the technical story cleanly.

## What This Shows

- a Rust hot-path engine for command execution and output reduction
- the JSON contract between a higher-level CLI and the engine
- a tiny Python caller example that demonstrates the boundary
- architecture notes for the reducer model

## What This Does Not Include

- the full private CLI and database layer
- machine-local install scripts and shell profile changes
- workshop logs, handoff files, and house-specific runtime state
- the complete internal operator workflow

## Repo Layout

- `engine/`
  - the Rust prototype binary, `ctx-engine`
- `docs/architecture.md`
  - reducer model and system shape
- `docs/contract-v1.md`
  - the engine request/response contract
- `examples/python_bridge.py`
  - minimal example caller
- `examples/request.execute_and_reduce.json`
  - example engine payload

## Build

```bash
cd engine
cargo check
```

## Demo

```bash
cd engine
cargo build
cd ..
python3 examples/python_bridge.py
```

## Framing

`ctx-preview` is portfolio code: real implementation, intentionally partial.

The point is to show:

- boundary design
- reducer heuristics
- execution capture shape
- a Rust migration path from a Python prototype
