# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Blora Agent contributors

import json
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from blora_agent import DaemonAgent, open_agent


class LocalDaemonTests(unittest.TestCase):
    def setUp(self):
        self.calls = []
        calls = self.calls

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def send_json(self, payload, status=200):
                body = json.dumps(payload).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                calls.append((self.path, self.headers.get("Authorization")))
                if self.path == "/health":
                    return self.send_json({"service": "blora-daemon", "protocol_version": 1,
                                           "status": "ready", "capabilities": [
                                               "sessions.read", "sessions.create", "runs.status", "events.history"]})
                if self.path == "/api/sessions":
                    return self.send_json([{"id": "ses_1"}])
                if self.path == "/api/sessions/ses_1":
                    return self.send_json({"id": "ses_1", "transcript": []})
                if self.path == "/api/sessions/ses_1/runs/req-1":
                    return self.send_json({"status": "succeeded", "run_id": "run_1"})
                return self.send_json({}, 404)

            def do_POST(self):
                calls.append((self.path, self.headers.get("Authorization")))
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length) or b"{}")
                if self.path == "/api/sessions":
                    return self.send_json({"id": "ses_1"})
                if self.path == "/api/sessions/ses_1/runs":
                    self.server.last_run = body
                    return self.send_json({"status": "accepted"}, 202)
                return self.send_json({}, 404)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.endpoint = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()

    def test_local_connection_and_durable_request_lookup(self):
        agent = open_agent(mode="local", endpoint=self.endpoint, token="test-token")
        self.assertIsInstance(agent, DaemonAgent)
        session = agent.open_session("ses_1")
        run = session.run("hello", request_id="req-1")
        self.assertEqual(self.server.last_run, {"request_id": "req-1", "prompt": "hello", "mock": False})
        self.assertEqual(run.wait(timeout=1)["run_id"], "run_1")
        self.assertEqual(session.run_by_request_id("req-1").status()["status"], "succeeded")
        agent.close()
        self.assertTrue(all(auth in {None, "Bearer test-token"} for _, auth in self.calls))
        self.assertTrue(any(path == "/health" and auth is None for path, auth in self.calls))

    def test_rejects_non_loopback_and_missing_mode(self):
        with self.assertRaisesRegex(Exception, "loopback"):
            DaemonAgent.connect(endpoint="http://example.com:8787", token="x")
        with self.assertRaisesRegex(Exception, "mode"):
            open_agent(mode="automatic")


if __name__ == "__main__":
    unittest.main()
