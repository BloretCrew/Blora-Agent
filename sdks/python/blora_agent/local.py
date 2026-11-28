# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Blora Agent contributors

"""Client for an already-running loopback Blora daemon."""

from __future__ import annotations

import json
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from typing import Any, Iterator, Optional

from .client import BloraError


class DaemonAgent:
    """HTTP/SSE client for a local Blora daemon; closing it never stops the daemon."""

    def __init__(self, endpoint: str, token: str) -> None:
        parsed = urllib.parse.urlsplit(endpoint)
        if (parsed.scheme != "http" or parsed.hostname not in {"127.0.0.1", "::1"}
                or not parsed.port or parsed.username or parsed.password or parsed.path not in {"", "/"}
                or parsed.query or parsed.fragment):
            raise BloraError("local daemon endpoint must be an HTTP loopback origin with an explicit port")
        if not isinstance(token, str) or not token or len(token) > 4096 or any(c.isspace() for c in token):
            raise BloraError("invalid local daemon token")
        self._origin = f"http://{parsed.netloc}"
        self._token = token
        self._closed = False
        health = self._json("/health", authenticated=False)
        required = {"sessions.read", "sessions.create", "runs.status", "events.history"}
        if (health.get("service") != "blora-daemon" or health.get("protocol_version") != 1
                or health.get("status") != "ready" or not required.issubset(health.get("capabilities", []))):
            raise BloraError("incompatible Blora daemon protocol or capabilities")
        self._json("/api/sessions")

    @classmethod
    def connect(cls, *, endpoint: str, token: str) -> "DaemonAgent":
        return cls(endpoint, token)

    def _request(self, path: str, method: str = "GET", body: Any = None, timeout: float = 10,
                 authenticated: bool = True) -> bytes:
        if self._closed:
            raise BloraError("daemon connection is closed")
        data = None if body is None else json.dumps(body).encode()
        headers = {"Accept": "application/json, text/event-stream"}
        if authenticated:
            headers["Authorization"] = f"Bearer {self._token}"
        if data is not None:
            headers["Content-Type"] = "application/json"
        request = urllib.request.Request(self._origin + path, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(request, timeout=timeout) as response:
                payload = response.read(32 * 1024 * 1024 + 1)
                if len(payload) > 32 * 1024 * 1024:
                    raise BloraError("daemon response exceeds size limit")
                return payload
        except urllib.error.HTTPError as error:
            raise BloraError(f"daemon request failed (HTTP {error.code})", {"status": error.code}) from error
        except (urllib.error.URLError, TimeoutError, OSError) as error:
            raise BloraError("daemon connection failed") from error

    def _json(self, path: str, method: str = "GET", body: Any = None, authenticated: bool = True) -> Any:
        try:
            return json.loads(self._request(path, method, body, authenticated=authenticated))
        except (json.JSONDecodeError, UnicodeDecodeError) as error:
            raise BloraError("invalid daemon JSON response") from error

    @staticmethod
    def _segment(value: str) -> str:
        if (not isinstance(value, str) or not value or value in {".", ".."}
                or any(ord(char) < 32 or ord(char) == 127 for char in value)
                or "/" in value or "\\" in value):
            raise BloraError("invalid daemon path identifier")
        return urllib.parse.quote(value, safe="")

    def list_sessions(self) -> list[dict[str, Any]]:
        return self._json("/api/sessions")

    def create_session(self, *, title: Optional[str] = None, workspace: Optional[str] = None,
                       mode: Optional[str] = None) -> "DaemonSession":
        result = self._json("/api/sessions", "POST", {"title": title, "workspace": workspace, "mode": mode})
        return DaemonSession(self, result["id"])

    def open_session(self, session_id: str) -> "DaemonSession":
        session = DaemonSession(self, session_id)
        session.snapshot()
        return session

    def close(self) -> None:
        self._closed = True
        self._token = ""

    def __enter__(self) -> "DaemonAgent":
        return self

    def __exit__(self, *_exc: Any) -> None:
        self.close()


class DaemonSession:
    def __init__(self, agent: DaemonAgent, session_id: str) -> None:
        self.agent = agent
        self.id = session_id
        self._path = f"/api/sessions/{agent._segment(session_id)}"

    def snapshot(self) -> dict[str, Any]:
        return self.agent._json(self._path)

    def run(self, prompt: str, *, request_id: Optional[str] = None, mock: bool = False) -> "DaemonRun":
        request_id = request_id or str(uuid.uuid4())
        run = DaemonRun(self, request_id)
        self.agent._json(self._path + "/runs", "POST", {"request_id": request_id, "prompt": prompt, "mock": mock})
        return run

    def run_by_request_id(self, request_id: str) -> "DaemonRun":
        return DaemonRun(self, request_id)

    def cancel_active_run(self) -> dict[str, Any]:
        return self.agent._json(self._path + "/cancel", "POST", {})

    def events(self, *, after: int = 0) -> Iterator[dict[str, Any]]:
        cursor = after
        while not self.agent._closed:
            try:
                request = urllib.request.Request(
                    self.agent._origin + f"{self._path}/events?after={cursor}",
                    headers={"Accept": "text/event-stream", "Authorization": f"Bearer {self.agent._token}"},
                )
                with urllib.request.urlopen(request, timeout=60) as response:
                    if not response.headers.get("Content-Type", "").startswith("text/event-stream"):
                        raise BloraError("expected daemon SSE stream")
                    frame: list[str] = []
                    for raw in response:
                        line = raw.decode("utf-8").rstrip("\r\n")
                        if not line:
                            data = "\n".join(part[5:].lstrip() for part in frame if part.startswith("data:"))
                            frame.clear()
                            if not data:
                                continue
                            event = json.loads(data)
                            if event.get("type") in {"snapshot", "heartbeat"}:
                                continue
                            if event.get("type") == "resync_required":
                                break
                            sequence = event.get("sequence")
                            if not isinstance(sequence, int) or sequence != cursor + 1:
                                break
                            cursor = sequence
                            yield event
                        else:
                            frame.append(line)
            except (urllib.error.URLError, TimeoutError):
                time.sleep(0.25)

    def _history(self, after: int) -> dict[str, Any]:
        return self.agent._json(f"{self._path}/events/history?after={after}&limit=100")


class DaemonRun:
    TERMINAL = {"succeeded", "failed", "cancelled", "interrupted"}

    def __init__(self, session: DaemonSession, request_id: str) -> None:
        self.session = session
        self.request_id = request_id

    def status(self) -> dict[str, Any]:
        return self.session.agent._json(f"{self.session._path}/runs/{self.session.agent._segment(self.request_id)}")

    def wait(self, timeout: float = 300) -> dict[str, Any]:
        deadline = time.monotonic() + timeout
        while True:
            result = self.status()
            if result.get("status") in self.TERMINAL:
                return result
            if result.get("status") != "running":
                raise BloraError("unknown daemon run status")
            if time.monotonic() >= deadline:
                raise BloraError("daemon run wait timed out")
            time.sleep(0.25)
