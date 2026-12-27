#!/usr/bin/env python3
"""Exercise search in a native Rustic window against a private loopback server."""

import argparse
import base64
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time

from any_website_gate import decode_png_rgba

PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
)
HOME = b"""<!doctype html><meta charset=utf-8>
<link rel=stylesheet href=/first.css><link rel=stylesheet href=/last.css>
<style>body{margin:0}input{width:300px;height:60px}</style>
<form action="/results"><input name=q id=q><button>Search</button></form>
<script>document.getElementById('q').oninput=function(){
document.body.style.backgroundColor='lime'}</script>
<div style="height:2000px"></div><img src="/slow.png">"""


def run(binary, case, folder):
    start = time.monotonic()
    events = {}

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            events.setdefault(self.path, time.monotonic() - start)
            mime = "text/html"
            if self.path == "/":
                data = HOME
                if case == "missing-handler":
                    data = data.replace(b"oninput", b"onmissing")
                if case == "busy":
                    data += b"<script>for(let i=0;i<100000;i++){Math.sqrt(i)}</script>"
            elif self.path == "/results?q=a":
                data = b'<a href="/article" style="display:block;height:80px">First result</a>'
            elif self.path == "/article":
                data = "<meta charset=utf-8><h1>Article</h1><p dir=rtl>مرحبا Rustic</p>".encode()
            elif self.path == "/slow.png":
                if case == "slow":
                    time.sleep(10)
                events["image_reply"] = time.monotonic() - start
                if case == "failed":
                    self.send_error(404)
                    return
                data, mime = PNG, "image/png"
            elif self.path in ("/first.css", "/last.css"):
                first = self.path == "/first.css"
                if first and case == "style":
                    time.sleep(1)
                data = b"body{background:red}" if first else b"body{background:blue}"
                mime = "text/css"
            else:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", mime)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    mod = "meta" if sys.platform == "darwin" else "ctrl"
    script = ("click 274,100;key a;key b;key Backspace;key Enter;frame;"
              f"click 270,93;frame;key alt+Left;frame;key {mod}+t;key {mod}+w")
    env = dict(os.environ, RUSTIC_PHASE_TIMING="1", RUSTIC_ZEN_SIDEBAR="1",
               RUSTIC_TEST_WINDOW_SCRIPT=script, RUSTIC_TEST_WINDOW_CAPTURE=str(folder))
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        grant = f"http://fixture.test=127.0.0.1:{server.server_port}"
        try:
            result = subprocess.run(
                [binary, "view", "--window", "1024x768", "--allow-origin", grant,
                 "http://fixture.test/"], env=env, capture_output=True, text=True, timeout=60)
        finally:
            server.shutdown()
    log = result.stdout + result.stderr
    (folder / "window.log").write_text(log, encoding="utf-8")
    trace = []
    for line in log.splitlines():
        if line.startswith('"rustic-live '):
            line = json.loads(line)
        if line.startswith("rustic-live "):
            trace.append(json.loads(line.removeprefix("rustic-live ")))
    (folder / "trace.json").write_text(json.dumps(trace, indent=2), encoding="utf-8")

    def background(frame):
        w, h, rgba = decode_png_rgba((folder / f"frame-{frame}.png").read_bytes())
        i = 4 * ((h // 2) * w + w // 2)
        return rgba[i:i + 3]

    checks = {
        "exit": result.returncode == 0 and "window: done" in log and "load=failed" not in log,
        "edited_query": "/results?q=a" in events,
        "article": "/article" in events,
        "back": "history=2/3" in log,
        "tabs": "tabs=2 active=1" in log and "tabs=1 active=0" in log.split("tabs=2 active=1")[-1],
        "image_requested": "/slow.png" in events,
        "styled": background(1) == bytes((0, 0, 255)),
        "input_handler": background(3) == bytes((0, 255, 0)),
    }
    if case == "slow":
        checks["before_reply"] = events.get("/article", float("inf")) < events.get("image_reply", float("inf"))
        checks["pending_at_input"] = any(e["event"] == "frame" and e["frame"] > 1
                                         and e["images"] for e in trace)
    print(json.dumps(dict(case=case, checks=checks, seconds=events, trace_events=len(trace))))
    return all(checks.values())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    parser.add_argument("--case", choices=["fast", "slow", "failed", "style", "busy",
                                           "missing-handler"], default="slow")
    parser.add_argument("--out", type=Path, help="New directory for window PNGs, log and traces")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        folder = args.out or Path(tmp)
        if args.out:
            folder.mkdir(parents=True)
        return 0 if run(args.binary, args.case, folder) else 1


if __name__ == "__main__":
    sys.exit(main())
