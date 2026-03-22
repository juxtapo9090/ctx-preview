# Architecture

`ctx` started as a wrapper-first command capture tool:

- run a command
- preserve exit behavior
- capture stdout and stderr as ordered events
- store searchable history
- reduce noisy output into deterministic receipts when full replay is wasteful

This preview focuses on the hot path rather than the full product shell.

## Shape

```text
CLI / caller
  |
  | validates input, loads policy, decides runtime paths
  v
ctx-engine (Rust)
  |
  | executes child process
  | captures stdout/stderr as ordered chunk events
  | detects binary output
  | chooses a reducer mode
  | renders summary + reduced summary
  v
Structured JSON response
```

## Reducer Goal

The reducer is not trying to be clever prose. It is trying to keep operators and models in the green zone:

- short output stays full
- large output becomes a receipt
- command families can get domain-shaped summaries
- binary output is never treated like text

## Reducer Modes

- `full`
  - return everything when output is small or explicitly requested
- `head-tail`
  - show the start and end of large output with a clipped middle
- `errors-only`
  - bias toward failures, warnings, and file references
- `json-shape`
  - summarize JSON structure instead of dumping bodies
- `binary`
  - return a metadata receipt for binary output

## Why The Rust Engine Exists

The Python implementation proved the product shape. The Rust engine exists to tighten the hottest path:

- lower startup and execution overhead
- keep chunk capture and reduction deterministic
- make the execute-and-reduce contract explicit
- preserve a clean boundary so the higher-level CLI can stay in Python

## Boundary Rule

The higher-level layer should own:

- argument parsing
- policy loading
- persistence
- search/history features
- shell integration

The engine should own:

- process execution
- capture ordering
- binary detection
- reducer selection
- summary generation
