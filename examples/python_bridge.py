#!/usr/bin/env python3

from __future__ import annotations

import json
import subprocess
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
ENGINE = ROOT / "engine" / "target" / "debug" / "ctx-engine"


def main() -> int:
    if not ENGINE.exists():
        print("build the engine first: `cd engine && cargo build`")
        return 1

    request = {
        "action": "execute_and_reduce",
        "execute": {
            "argv": ["bash", "-lc", "printf 'alpha\\nwarn: demo\\nomega\\n'"],
            "cwd": str(ROOT),
            "env": {"PATH": "/usr/bin:/bin"},
        },
        "reduce": {
            "raw_command": "printf 'alpha\\nwarn: demo\\nomega\\n'",
            "requested_mode": "auto",
            "display_mode": "summary",
            "run_id": 42,
        },
    }

    proc = subprocess.run(
        [str(ENGINE)],
        input=json.dumps(request),
        text=True,
        capture_output=True,
        check=False,
    )

    print(f"exit={proc.returncode}")
    if proc.stdout:
        print(proc.stdout)
    if proc.stderr:
        print(proc.stderr)
    return proc.returncode


if __name__ == "__main__":
    raise SystemExit(main())
