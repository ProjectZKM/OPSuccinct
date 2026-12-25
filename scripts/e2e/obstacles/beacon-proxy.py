#!/usr/bin/env python3
"""Passes requests to a Beacon node. While the file FAILING exists, the
light-client finality update is answered with 503: the service then finds
no checkpoint to register.

    beacon-proxy.py UPSTREAM PORT FAILING
"""
import os
import sys
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

upstream, port, failing = sys.argv[1].rstrip("/"), int(sys.argv[2]), sys.argv[3]
FINALITY = "/eth/v1/beacon/light_client/finality_update"


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.startswith(FINALITY) and os.path.exists(failing):
            self.answer(503, "text/plain", b"finality update withheld")
            return

        headers = {k: v for k, v in self.headers.items() if k.lower() == "accept"}
        try:
            reply = urllib.request.urlopen(urllib.request.Request(upstream + self.path, headers=headers))
            status, kind, body = reply.status, reply.headers.get("Content-Type"), reply.read()
        except urllib.error.HTTPError as e:
            status, kind, body = e.code, e.headers.get("Content-Type"), e.read()

        self.answer(status, kind or "application/json", body)

    def answer(self, status, kind, body):
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
