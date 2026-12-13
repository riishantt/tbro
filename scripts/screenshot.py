"""Render the TUI into a text screen buffer, so the layout can actually be inspected.

`ratatui` paints by moving the cursor and writing runs, so the raw pty output is not the
screen. This applies the cursor-positioning subset of the escapes to a grid, which is
enough to see what the user would see.
"""

import codecs
import fcntl
import os
import pty
import re
import select
import struct
import subprocess
import sys
import termios
import time

BIN = "./target/release/tbro"
PROFILE = "/tmp/sb-tui-test"


class Screen:
    def __init__(self, cols, rows):
        self.cols = cols
        self.rows = rows
        self.grid = [[" "] * cols for _ in range(rows)]
        self.x = 0
        self.y = 0

    def put(self, ch):
        if self.y < self.rows and self.x < self.cols:
            self.grid[self.y][self.x] = ch
        self.x += 1
        if self.x >= self.cols:
            self.x = 0
            self.y = min(self.y + 1, self.rows - 1)

    def text(self):
        return "\n".join("".join(row).rstrip() for row in self.grid)


CSI = re.compile(r"\x1b\[([0-9;?]*)([a-zA-Z])")
OSC = re.compile(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)")
# Kitty's graphics protocol is an APC string: ESC _ ... ESC \. It carries base64 image
# data, which is exactly the sort of thing that looks like a screenful of rendering bugs
# if it is painted into the grid instead of skipped.
APC = re.compile(r"\x1b_[^\x1b]*\x1b\\", re.S)
# An escape that runs to the end of the buffer without its final byte.
INCOMPLETE = re.compile(r"\x1b(?:\[[0-9;?]*|\][^\x07\x1b]*|_[^\x1b]*|)\Z")


def feed(screen, data):
    """Apply `data` to `screen`, returning any trailing partial escape sequence.

    A read from the pty can end in the middle of an escape. Applying it as text would
    print the sequence into the grid and shift everything after it, which looks exactly
    like a rendering bug in the browser. The caller hands the remainder back next time.
    """
    i = 0
    while i < len(data):
        ch = data[i]
        if ch == "\x1b":
            # An escape that has not finished arriving yet: keep it for the next chunk.
            if INCOMPLETE.match(data, i):
                return data[i:]
            m = APC.match(data, i)
            if m:
                i = m.end()
                continue
            m = OSC.match(data, i)
            if m:
                i = m.end()
                continue
            m = CSI.match(data, i)
            if m:
                params, cmd = m.group(1), m.group(2)
                nums = [int(p) for p in params.split(";") if p.isdigit()]
                if cmd == "H":
                    screen.y = (nums[0] - 1) if nums else 0
                    screen.x = (nums[1] - 1) if len(nums) > 1 else 0
                elif cmd == "J":
                    for r in range(screen.rows):
                        screen.grid[r] = [" "] * screen.cols
                    screen.x = screen.y = 0
                elif cmd == "K":
                    for c in range(screen.x, screen.cols):
                        screen.grid[screen.y][c] = " "
                elif cmd == "A":
                    screen.y = max(0, screen.y - (nums[0] if nums else 1))
                elif cmd == "B":
                    screen.y = min(screen.rows - 1, screen.y + (nums[0] if nums else 1))
                elif cmd == "C":
                    screen.x = min(screen.cols - 1, screen.x + (nums[0] if nums else 1))
                elif cmd == "D":
                    screen.x = max(0, screen.x - (nums[0] if nums else 1))
                i = m.end()
                continue
            i += 2
            continue
        if ch == "\r":
            screen.x = 0
        elif ch == "\n":
            screen.y = min(screen.rows - 1, screen.y + 1)
        elif ch == "\b":
            screen.x = max(0, screen.x - 1)
        elif ch >= " ":
            screen.put(ch)
        i += 1
    return ""


def shoot(args, keys, cols=110, rows=32, settle=2.0):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

    env = dict(os.environ)
    env["TERM"] = "xterm-256color"
    env.pop("NO_COLOR", None)

    proc = subprocess.Popen(
        [BIN, "--profile", PROFILE] + args,
        stdin=slave, stdout=slave, stderr=slave, env=env, close_fds=True,
    )
    os.close(slave)

    screen = Screen(cols, rows)

    pending = ""
    # A read can also split a multi-byte character; an incremental decoder holds the
    # partial bytes rather than turning them into replacement characters.
    decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")

    def drain(seconds):
        nonlocal pending
        end = time.time() + seconds
        while time.time() < end:
            r, _, _ = select.select([master], [], [], 0.1)
            if r:
                try:
                    chunk = os.read(master, 65536)
                except OSError:
                    return
                if not chunk:
                    return
                pending = feed(screen, pending + decoder.decode(chunk))

    drain(settle)
    for delay, seq in keys:
        os.write(master, seq)
        drain(delay)

    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)
    os.close(master)
    return screen.text()


if __name__ == "__main__":
    which = sys.argv[1] if len(sys.argv) > 1 else "article"
    if which == "article":
        out = shoot(["https://example.com/"], [])
    elif which == "settings":
        out = shoot(["tbro://settings"], [(0.5, b"\t")])
    elif which == "help":
        out = shoot(["tbro://help"], [])
    elif which == "forms":
        out = shoot(["tbro://home"], [])
    elif which == "wiki":
        out = shoot(["https://en.wikipedia.org/wiki/Rust_(programming_language)"], [], settle=4.0)
    else:
        out = shoot([which], [], settle=3.0)
    print(out)
