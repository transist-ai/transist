"""Synthetic three-file review producer and approved consumer."""

import json
import os
from pathlib import Path
import sys

mode, value = sys.argv[1:]
root = Path(value)
if mode == "draft":
    decision = json.loads(os.environ.get("TRANSIST_GATE_DECISION_JSON", "{}"))
    root.mkdir(exist_ok=True)
    for name in ("overview.md", "design.md", "tasks.md"):
        (root / name).write_text(decision.get("reason", "R1") + "\n")
    print(json.dumps({"received_decision": decision}))
elif mode == "consume":
    print(json.dumps({"files": {p.name: p.read_text() for p in sorted(root.iterdir())}}))
else:
    raise SystemExit("unexpected probe mode")
