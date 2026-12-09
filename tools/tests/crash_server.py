#!/usr/bin/env python3
"""Mock crash API for tools/tests/crash.sh.

  crash_server.py <dir>      binds a free port on 127.0.0.1, writes it to <dir>/port,
                             saves every POST body as <dir>/req.<n> (headers in
                             <dir>/req.<n>.hdr) and answers 201 -- or 500 while the
                             file <dir>/fail exists.
"""
import http.server
import os
import sys

d = sys.argv[1]
count = 0


class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        global count
        n = int(self.headers.get("Content-Length", 0))
        body = self.rfile.read(n)
        count += 1
        with open(os.path.join(d, "req.%d" % count), "wb") as f:
            f.write(body)
        with open(os.path.join(d, "req.%d.hdr" % count), "w") as f:
            f.write(self.path + "\n" + str(self.headers))
        code = 500 if os.path.exists(os.path.join(d, "fail")) else 201
        self.send_response(code)
        self.end_headers()
        self.wfile.write(b"ok")

    def log_message(self, *a):
        pass


srv = http.server.HTTPServer(("127.0.0.1", 0), H)
with open(os.path.join(d, "port.tmp"), "w") as f:
    f.write(str(srv.server_address[1]))
os.rename(os.path.join(d, "port.tmp"), os.path.join(d, "port"))
srv.serve_forever()
