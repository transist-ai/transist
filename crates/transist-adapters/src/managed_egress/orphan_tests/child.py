# SPDX-License-Identifier: MPL-2.0
"""APP plugin and its detached client for the native broker lifetime test."""

import base64
import errno
import fcntl
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import time
from urllib.parse import urlsplit


LIVE = Path("fixture-live")
RETRY = Path("retry")
signal.alarm(90)


def detached_client(parent_pid):
    assert os.getppid() == parent_pid
    assert os.getsid(0) == os.getpid()
    proxy = urlsplit(os.environ["HTTPS_PROXY"])
    assert proxy.hostname == "127.0.0.1"
    endpoint = (proxy.hostname, proxy.port)
    auth = base64.b64encode(f"{proxy.username}:{proxy.password}".encode()).decode()

    with open("orphan.lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        with socket.create_connection(endpoint, timeout=5) as client:
            client.sendall(
                b"CONNECT api.example.test:443 HTTP/1.1\r\n"
                b"Host: api.example.test:443\r\n"
                + f"Proxy-Authorization: Basic {auth}\r\n\r\n".encode()
            )
            with client.makefile("rb") as response:
                assert response.readline() == b"HTTP/1.1 200 Connection Established\r\n"
                assert response.readline() == b"\r\n"
            # Stop before TLS so the test cannot reach an upstream server.
        Path("ready").touch()
        while LIVE.exists():
            if RETRY.exists() and os.getppid() != parent_pid:
                with socket.socket() as client:
                    client.settimeout(3)
                    result = client.connect_ex(endpoint)
                assert result == errno.ECONNREFUSED, result
                Path("refused").touch()
                return
            time.sleep(0.02)


def invoke():
    assert json.loads(sys.stdin.readline())["type"] == "app.handshake.request.v1"
    print(json.dumps({
        "type": "app.handshake.response.v1", "protocol_version": "app.v1",
        "plugin": {"id": "plugin", "version": "1.0.0"}, "adapter_kind": "process",
        "capabilities": {"actions": ["run"], "supports_cancel": False,
                         "supports_health": False, "supports_artifact_hints": False,
                         "supports_evidence_hints": False},
    }), flush=True)
    assert json.loads(sys.stdin.readline())["type"] == "app.invoke.request.v1"
    with open("orphan.log", "w") as log:
        subprocess.Popen(
            [sys.executable, "-B", __file__, str(os.getpid())],
            stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True,
        )

    # Do not watch stdin: the adapter closes it immediately after invoke.
    # On macOS, let the client reconnect only after this parent has exited.
    while LIVE.exists() and not (sys.platform == "darwin" and RETRY.exists()):
        time.sleep(0.02)


if len(sys.argv) == 1:
    invoke()
else:
    detached_client(int(sys.argv[1]))
