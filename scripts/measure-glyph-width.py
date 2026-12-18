"""Measure a glyph's display width in the running terminal.

Click targets on the toolbar are column spans, so a glyph that occupies two
cells shifts every icon after it and sends a click to the wrong action. The
width of a Nerd Font symbol is a property of the terminal's font and Unicode
database, not something Python can decide, so this asks the terminal itself:

  1. put the cursor at column 1, print the glyph,
  2. ask for the cursor position (CPR, `ESC [ 6 n`),
  3. the reply's column minus 1 is how many cells the glyph advanced.

stdin/stdout must be the pane's tty, raw so the reply is not buffered waiting
for a newline.
"""
import os
import sys

CANDIDATES = [
    # geometric (what the toolbar uses today)
    "▣",  # ▣
    "▤",  # ▤
    "◈",  # ◈
    "↻",  # ↻
    # Nerd Font: folder / folder-open / terminal / plus / sync / refresh
    "",  #
    "",  #
    "",  #
    "",  #
    "",  #
    "",  #
    "",  #
    "",  #
    # codicon-ish shapes frex uses
    "",  #
    "",  #
    "",  #
]


def width_of(fd: int, glyph: str) -> int:
    sys.stdout.write("\r\x1b[1G" + glyph + "\x1b[6n")
    sys.stdout.flush()
    reply = b""
    while not reply.endswith(b"R"):
        chunk = os.read(fd, 1)
        if not chunk:
            raise SystemExit("the terminal closed")
        reply += chunk
    # ESC [ row ; col R
    col = int(reply.split(b";")[1][:-1])
    # The glyph started at column 1; the cursor now sits one past its last
    # cell, so the glyph covered columns 1..col-1.
    return col - 1


def main() -> int:
    fd = sys.stdin.fileno()
    saved = None
    try:
        import termios
        import tty

        saved = termios.tcgetattr(fd)
        tty.setraw(fd)
    except Exception as e:  # no tty: report and leave
        sys.stdout.write(f"\r\nno raw mode: {e}\r\n")
        return 1
    try:
        for glyph in CANDIDATES:
            try:
                w = width_of(fd, glyph)
            except Exception as e:
                w = f"error: {e}"
            # Clear the line before printing the report, so the measured
            # glyphs do not pile up in the captured screen.
            sys.stdout.write(f"\r\x1b[2K U+{ord(glyph):04X} width={w}\r\n")
            sys.stdout.flush()
    finally:
        import termios

        termios.tcsetattr(fd, termios.TCSADRAIN, saved)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
