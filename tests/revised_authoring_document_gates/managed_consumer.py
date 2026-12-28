#!/usr/bin/env python3
# SPDX-License-Identifier: MPL-2.0
"""APP fixture for reviewed document reads and local CONNECT."""

import base64
import json
import os
from pathlib import Path
import socket
import sys
from urllib.parse import urlsplit


def emit(frame):
    print(json.dumps(frame), flush=True)


def connect_to_broker(proxy):
    endpoint = urlsplit(os.environ["HTTPS_PROXY"])
    assert endpoint.scheme == "http" and endpoint.hostname == "127.0.0.1"
    proxy.settimeout(3)
    proxy.connect(("127.0.0.1", endpoint.port))
    credentials = f"{endpoint.username}:{endpoint.password}".encode("ascii")
    auth = base64.b64encode(credentials)
    authority = b"api.example.test:443"
    proxy.sendall(
        b"CONNECT " + authority + b" HTTP/1.1\r\nHost: " + authority
        + b"\r\nProxy-Authorization: Basic " + auth + b"\r\n\r\n"
    )
    with proxy.makefile("rb") as response:
        assert response.readline(256) == b"HTTP/1.1 200 Connection Established\r\n"
        assert response.readline(256) == b"\r\n"


def result(request, output):
    emit(
        {
            "type": "app.invoke.result.v1",
            "protocol_version": "app.v1",
            "invoke_id": request["invoke_id"],
            "status": "success",
            "output": {"ok": True, **output},
            "artifact_hints": [],
            "evidence_hints": [],
            "metrics": {},
            "usage": None,
            "error": None,
        }
    )


with Path("startups").open("a") as log:
    log.write("started\n")
json.loads(sys.stdin.readline())
emit(
    {
        "type": "app.handshake.response.v1",
        "protocol_version": "app.v1",
        "plugin": {"id": "fixture.documents", "version": "0.1.0"},
        "adapter_kind": "process",
        "capabilities": {
            "actions": ["call", "strict", "typed"],
            "supports_cancel": False,
            "supports_health": False,
            "supports_artifact_hints": True,
            "supports_evidence_hints": False,
        },
    }
)
line = sys.stdin.readline()
if not line:
    sys.exit(0)
request = json.loads(line)
ops = request["input"]["ops"]
if len(ops) == 1:
    writer, = ops
    assert writer["op"] == "write"
    with Path(writer["path"]).open("xb") as target:
        target.write(writer["content"].encode())
    result(request, {})
else:
    source, target = ops
    assert source["op"] == "read" and target["op"] == "write_response"
    payload = Path(source["path"]).read_bytes()
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as proxy:
        connect_to_broker(proxy)
        # Record what the client saw through a local file instead of sending it.
        with Path("observed-payload").open("xb") as observed:
            observed.write(payload)
        with Path(target["path"]).open("xb") as response:
            response.write(b"response: " + payload)
        result(request, {"connect_status": 200})
        # Send no ClientHello. The broker closes the socket on the terminal result.
        assert proxy.recv(1) == b""
