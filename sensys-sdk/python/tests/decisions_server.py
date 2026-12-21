"""A stand-in decisions server for tests: `python decisions_server.py`
prints its port, then answers POSTs like a System 1 decision model.

Every `noul` question gets 0.97 when the state mentions a floor price and
0.02 otherwise. A state containing DOWN gets HTTP 503, and one containing
SLOW is answered after 0.3 seconds. Requests are logged
to the file named by argv[1], one JSON line each."""

import json
import sys
import time
from http.server import BaseHTTPRequestHandler, HTTPServer


class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        with open(sys.argv[1], "a") as log:
            log.write(json.dumps({"path": self.path, "auth": self.headers.get("Authorization"), "body": body}) + "\n")
        state = body["state"]
        if "SLOW" in state:
            time.sleep(0.3)
        if "DOWN" in state:
            self.send_response(503)
            self.end_headers()
            return
        p = 0.97 if "floor price" in state else 0.02
        answers = {name: {"type": "noul", "noul": p} for name in body["questions"]}
        text = json.dumps({"model": "fake-1", "answers": answers}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(text)))
        self.end_headers()
        self.wfile.write(text)

    def log_message(self, *args):
        pass


if __name__ == "__main__":
    server = HTTPServer(("127.0.0.1", 0), Handler)
    print(server.server_address[1], flush=True)
    server.serve_forever()
