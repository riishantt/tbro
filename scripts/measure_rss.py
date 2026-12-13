"""Measure peak RSS for each terminal browser on the same page.

Runs each browser in a pty against a locally served copy of the page, samples RSS while it
works, and reports the peak. Serving locally removes network variance and means every
browser sees byte-identical input.
"""

import http.server
import os
import pty
import select
import socketserver
import subprocess
import sys
import threading
import time

# The page to serve. Override with the first argument, so the same script measures both
# the large and the small case without editing it.
PAGE = sys.argv[1] if len(sys.argv) > 1 else "/tmp/wiki.html"
PORT = 8731
URL = f"http://127.0.0.1:{PORT}/page.html"


class Handler(http.server.BaseHTTPRequestHandler):
    body = b""

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(self.body)))
        self.end_headers()
        self.wfile.write(self.body)

    def log_message(self, *args):
        pass


def serve():
    Handler.body = open(PAGE, "rb").read()
    socketserver.TCPServer.allow_reuse_address = True
    httpd = socketserver.TCPServer(("127.0.0.1", PORT), Handler)
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    return httpd


def rss_kb(pid):
    """Resident set size of a process and its children, in kB."""
    try:
        out = subprocess.run(
            ["ps", "-o", "rss=,pid=,ppid=", "-ax"], capture_output=True, text=True, timeout=5
        ).stdout
    except Exception:
        return 0
    procs = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) != 3:
            continue
        try:
            procs[int(parts[1])] = (int(parts[0]), int(parts[2]))
        except ValueError:
            continue
    total = 0
    wanted = {pid}
    changed = True
    while changed:
        changed = False
        for p, (_, ppid) in procs.items():
            if ppid in wanted and p not in wanted:
                wanted.add(p)
                changed = True
    for p in wanted:
        if p in procs:
            total += procs[p][0]
    return total


def measure(name, argv, keys=b"", seconds=6.0, cols=110, rows=32):
    import fcntl
    import struct
    import termios

    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
    env = dict(os.environ)
    env["TERM"] = "xterm-256color"

    try:
        proc = subprocess.Popen(
            argv, stdin=slave, stdout=slave, stderr=slave, env=env, close_fds=True
        )
    except FileNotFoundError:
        os.close(master)
        os.close(slave)
        return None
    os.close(slave)

    peak = 0
    end = time.time() + seconds
    sent = False
    while time.time() < end:
        r, _, _ = select.select([master], [], [], 0.15)
        if r:
            try:
                os.read(master, 65536)
            except OSError:
                break
        peak = max(peak, rss_kb(proc.pid))
        if not sent and time.time() > end - seconds / 2 and keys:
            os.write(master, keys)
            sent = True
        if proc.poll() is not None:
            peak = max(peak, rss_kb(proc.pid))
            break

    if proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=4)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=4)
    try:
        os.close(master)
    except OSError:
        pass
    return peak


if __name__ == "__main__":
    if not os.path.exists(PAGE):
        print(f"missing {PAGE}", file=sys.stderr)
        sys.exit(1)
    httpd = serve()
    time.sleep(0.4)

    size = len(open(PAGE, "rb").read())
    print(f"page: {PAGE} ({size / 1024:.0f} kB), served at {URL}\n")

    targets = [
        ("tbro", ["./target/release/tbro", "--profile", "/tmp/sb-bench", URL]),
        ("lynx", ["lynx", URL]),
        ("w3m", ["w3m", URL]),
    ]

    results = []
    for name, argv in targets:
        peak = measure(name, argv, keys=b"jjjjjjjjjj", seconds=7.0)
        if peak is None:
            print(f"{name:<12} not installed")
            continue
        results.append((name, peak))
        print(f"{name:<12} {peak / 1024:6.1f} MB peak RSS")

    httpd.shutdown()
