# Contract V1

The engine is a JSON-in / JSON-out binary.

Invocation shape:

```bash
ctx-engine < request.json > response.json
```

On error, it exits non-zero and emits:

```json
{"error":"message"}
```

## Actions

- `detect_bypass`
- `reduce_only`
- `execute_and_reduce`

## Execute-And-Reduce Request

```json
{
  "action": "execute_and_reduce",
  "execute": {
    "argv": ["bash", "-lc", "printf 'hello\\n'"],
    "cwd": ".",
    "env": {
      "PATH": "/usr/bin:/bin"
    }
  },
  "reduce": {
    "raw_command": "printf 'hello\\n'",
    "requested_mode": "auto",
    "display_mode": "summary",
    "run_id": 1
  }
}
```

## Reduce-Only Request

```json
{
  "action": "reduce_only",
  "capture": {
    "stdout_b64": "aGVsbG8K",
    "stderr_b64": "",
    "exit_code": 0,
    "duration_ms": 1
  },
  "reduce": {
    "raw_command": "printf 'hello\\n'",
    "requested_mode": "auto",
    "display_mode": "summary",
    "run_id": 1
  }
}
```

## Response Fields

- `exit_code`
  - child process exit code
- `duration_ms`
  - wall-clock runtime
- `stdout_b64`
  - raw stdout bytes
- `stderr_b64`
  - raw stderr bytes
- `stdout_size`
  - raw stdout byte count
- `stderr_size`
  - raw stderr byte count
- `total_size`
  - combined size
- `events`
  - ordered interleaved stream chunks
- `binary_output`
  - whether output should be treated as binary
- `chosen_mode`
  - reducer mode actually used
- `summary`
  - terminal-oriented summary
- `reduced_summary`
  - model-oriented reduced receipt

## Auto Mode

When `requested_mode` is `auto`, the engine chooses a mode in this order:

1. `binary` if output is binary
2. command-family reducer if the command matches a known family
3. `errors-only` for obvious failure-heavy commands
4. `json-shape` if the combined output parses as JSON
5. `head-tail` if output crosses the size threshold
6. `full` otherwise
