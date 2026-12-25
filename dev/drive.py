#!/usr/bin/env python3
"""Click through the real desktop app in a window nobody sees. It stays open between calls.

  drive.py start NAME --media FOLDER [--exe FILE] [--size 1280x800] [--languages English,Simplified] [--checks 4]
      Open target/debug/reelign on a copy of FOLDER. If NAME exists, reopen it with its data.
      Several checks at once finish sooner. The app does one at a time unless told otherwise
  drive.py NAME shot FILE.png             the window as it is now. Look at it before choosing where to click
  drive.py NAME click X Y                 also: double X Y, move X Y, scroll X Y NOTCHES, drag X Y DX [DY], size W H
  drive.py NAME key KEY [MODIFIER]        such as: key Tab Shift_L, key f Control_L, key Return, key Escape
  drive.py NAME type TEXT                 anything a US keyboard has
  drive.py NAME clip FILE                 put the text in FILE on the clipboard
  drive.py NAME table                     what the catalog says about each title
  drive.py NAME sql "SELECT ..."          look into the catalog. It cannot be changed this way
  drive.py NAME until checked [MINUTES]   wait while checks run. "until done" waits for AI timing too.
      Ends once nothing goes on by itself: finished, paused, failed. After 10 minutes: exit code 3
  drive.py NAME stop                      close the window. "kill" ends the app at once

Actions return as soon as the window has reacted and come to rest, so take the screenshot right away.
They say so if nothing changed. The folder target/drive/NAME holds the copy of the videos, the settings,
the catalog and app.log. The real library of the person at this computer is never opened. Variables such
as REELIGN_SPEECH reach the app. Languages are called as in crates/reelign-app/src/catalog/targets.rs.

Needs Linux, Python 3.9, Xvfb, FFmpeg, Mesa's Vulkan driver for the CPU, python-xlib and Pillow. Example:

  cargo build --locked -p reelign-ui
  dev/drive.py start demo --media ~/some-videos
  dev/drive.py demo shot /tmp/demo.png
  dev/drive.py demo click 640 420
  dev/drive.py demo until checked 5
  dev/drive.py demo stop
"""
import argparse
import contextlib
import ctypes
import json
import mmap
import os
import re
import secrets
import shutil
import signal
import socket
import sqlite3
import struct
import subprocess
import sys
import threading
import time
from pathlib import Path

if sys.argv[1:2] in (["start"], ["serve"]):  # All other commands are quicker without these.
    try:
        from PIL import Image
        from Xlib import XK, X, Xatom, display
        from Xlib.ext import xtest
        from Xlib.protocol import event
    except ImportError as error:
        sys.exit(f"{error}. Run: python3 -m pip install python-xlib Pillow")

ROOT = Path(__file__).resolve().parent.parent
RUNS = (ROOT / "target").resolve() / "drive"
SCREEN = (2560, 1600)  # The largest size a window can get.
PATIENCE = 20  # Seconds for each step of "start" and for every other command except "until".
WITH_NUMBERS = ("click", "double", "move", "scroll", "drag", "size")
ACTIONS = (*WITH_NUMBERS, "key", "type", "clip", "shot", "catch_up", "stop", "kill")


def private(run):
    """An environment in which the app finds nothing of the person at this computer."""
    folders = {"HOME": run / "home", "XDG_RUNTIME_DIR": run / "runtime"}
    folders.update({f"XDG_{kind.upper()}_HOME": run / kind for kind in ("data", "config", "cache", "state")})
    own = [run, *folders.values(), run / "data/reelign"]
    for folder in (*own, run / "media"):
        if folder.resolve() != folder:
            sys.exit(f"Refusing to run: {folder} is a link to {folder.resolve()}.")
    for folder in own:
        folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    env = {**os.environ, **{name: str(folder) for name, folder in folders.items()}}
    env.pop("WAYLAND_DISPLAY", None)
    # File dialogs come from the session bus. The person's own bus would show them on the real screen.
    if env.get("DBUS_SESSION_BUS_ADDRESS", "").startswith(("unix:path=/run/user/", "unix:abstract=")):
        del env["DBUS_SESSION_BUS_ADDRESS"]
    for driver in Path("/usr/share/vulkan/icd.d").glob("lvp_icd*.json"):
        env.setdefault("VK_ICD_FILENAMES", str(driver))
    return env


class Window:
    screen_server = app = None

    def open(self, run, exe, size, languages, checks):
        # Without a cookie, everyone with an account on this computer could use the display.
        fields = (socket.gethostname().encode(), b"", b"MIT-MAGIC-COOKIE-1", secrets.token_bytes(16))
        cookie = b"\1\0" + b"".join(struct.pack(">H", len(field)) + field for field in fields)
        Path("cookie").write_bytes(cookie)
        os.environ["XAUTHORITY"] = str(run / "cookie")
        # Xvfb finds a free display itself. It keeps the screen in a file, which is quick to read.
        number, tell = os.pipe()
        options = f"-displayfd {tell} -screen 0 {SCREEN[0]}x{SCREEN[1]}x24 -fbdir . -nocursor"
        options += " -nolisten tcp -auth cookie"
        # If this process is killed, the display ends with it (PR_SET_PDEATHSIG), and the app with the display.
        end_with_us = lambda: ctypes.CDLL(None).prctl(1, signal.SIGTERM)
        self.screen_server = subprocess.Popen(
            ["Xvfb", *options.split()], pass_fds=[tell], stderr=subprocess.DEVNULL, preexec_fn=end_with_us
        )
        os.close(tell)
        os.environ["DISPLAY"] = ":" + os.read(number, 20).decode().strip()
        self.display = display.Display()
        with open("Xvfb_screen0", "rb") as file:
            self.screen = mmap.mmap(file.fileno(), 0, prot=mmap.PROT_READ)

        known = scanned(run)
        if (languages or checks) and not known:
            # This makes the catalog and ends, because there is nothing to check yet.
            subprocess.run([exe, "queue:work", "--stop-when-empty"], check=True)
            choose = "UPDATE preferences SET targets = ifnull(?, targets), check_limit = ifnull(?, check_limit)"
            with contextlib.closing(sqlite3.connect("data/reelign/reelign.sqlite")) as catalog, catalog:
                catalog.execute(choose, [languages and json.dumps(languages.split(",")), checks])
        self.app = subprocess.Popen([exe] if known else [exe, run / "media"])
        self.wait_for(self.find, "No window appeared")
        self.place(*size)
        self.wait_for(self.painted, "The window stayed empty")
        self.wait_for(lambda: scanned(run), "The app did not read the videos")
        self.settle(self.frame(), 0.3 if known else 1, still=0.3)

    def wait_for(self, ready, otherwise):
        end = time.monotonic() + PATIENCE
        while not ready():
            if self.app.poll() is not None or time.monotonic() > end:
                sys.exit(f"{otherwise}.")
            time.sleep(0.03)

    def find(self):
        for self.window in self.display.screen().root.query_tree().children:
            if self.window.get_attributes().map_state == X.IsViewable:
                return True

    def painted(self):
        return any(low != high for low, high in self.image().getextrema())

    def close(self):
        for process in filter(None, (self.app, self.screen_server)):
            process.terminate()
            process.wait()
        Path("socket").unlink(missing_ok=True)

    def frame(self):
        """The rows of the screen that the window is on."""
        self.display.sync()
        start = len(self.screen) - SCREEN[0] * SCREEN[1] * 4
        return self.screen[start : start + SCREEN[0] * self.height * 4]

    def image(self):
        image = Image.frombytes("RGB", (SCREEN[0], self.height), self.frame(), "raw", "BGRX")
        return image.crop((0, 0, self.width, self.height))

    def busy(self):
        """Whether the app computes or waits for the disk. Then "Updating..." is not its last word."""
        for thread in os.listdir(f"/proc/{self.app.pid}/task"):
            with contextlib.suppress(OSError), open(f"/proc/{self.app.pid}/task/{thread}/stat") as file:
                if file.read().rpartition(") ")[2][0] in "RD":
                    return True
        return False

    def settle(self, before, patience=0.6, still=0.12):
        """Wait until the window has changed and then, with no work left, stayed the same for a moment."""
        start = moved = worked = time.monotonic()
        last, changed = before, None
        while True:
            time.sleep(0.02)
            frame, now = self.frame(), time.monotonic()
            if self.busy():
                worked = now
            if frame != last:
                last, moved, changed = frame, now, changed or now
            elif now - moved >= still and now - worked >= 0.05 and (changed or now - start >= patience):
                return "ok" if changed else "nothing changed"
            if changed and now - changed >= 1:
                return "still busy"
            if not changed and now - start >= 3:
                return "nothing changed, but the app is busy"

    def send(self, kind, detail=0, **place):
        xtest.fake_input(self.display, kind, detail, **place)
        self.display.sync()

    def press(self, button, times=1):
        for _ in range(times):
            self.send(X.ButtonPress, button)
            time.sleep(0.02)
            self.send(X.ButtonRelease, button)

    def point(self, x, y):
        """Move the pointer and let the hover colour appear, so that it does not pass for the reaction."""
        before = self.frame()
        self.send(X.MotionNotify, x=x, y=y)
        self.settle(before, 0.2, still=0.05)
        return self.frame()

    def move(self, x, y):
        before = self.frame()
        self.send(X.MotionNotify, x=x, y=y)
        return self.settle(before)

    def click(self, x, y, times=1):
        before = self.point(x, y)
        self.press(1, times)
        return self.settle(before)

    def double(self, x, y):
        return self.click(x, y, 2)

    def scroll(self, x, y, notches):
        before = self.point(x, y)
        self.press(5 if notches > 0 else 4, abs(notches))
        return self.settle(before)

    def drag(self, x, y, dx, dy=0):
        before = self.point(x, y)
        self.send(X.ButtonPress, 1)
        for step in range(1, 9):
            time.sleep(0.02)
            self.send(X.MotionNotify, x=x + dx * step // 8, y=y + dy * step // 8)
        self.send(X.ButtonRelease, 1)
        return self.settle(before)

    def place(self, width, height):
        self.width, self.height = min(width, SCREEN[0]), min(height, SCREEN[1])
        self.window.configure(x=0, y=0, width=self.width, height=self.height)
        self.window.set_input_focus(X.RevertToParent, X.CurrentTime)

    def size(self, width, height):
        self.place(width, height)
        return self.settle(self.frame())

    def strike(self, *symbols):
        codes = [self.display.keysym_to_keycode(symbol) for symbol in symbols]
        if not all(codes):
            raise ValueError("The keyboard has no such key.")
        for code in codes:
            self.send(X.KeyPress, code)
        for code in reversed(codes):
            self.send(X.KeyRelease, code)

    def key(self, name, *modifiers):
        before = self.frame()
        self.strike(*map(XK.string_to_keysym, (*modifiers, name)))
        return self.settle(before)

    def type(self, *words):
        before = self.frame()
        for letter in map(ord, " ".join(words)):
            code = self.display.keysym_to_keycode(letter)
            needs_shift = self.display.keycode_to_keysym(code, 1) == letter
            self.strike(*[XK.XK_Shift_L] * needs_shift, letter)
        return self.settle(before)

    def clip(self, text):
        """Own the clipboard until something else is copied."""
        link = display.Display()
        owner = link.screen().root.create_window(0, 0, 1, 1, 0, X.CopyFromParent)
        clipboard, utf8, targets = map(link.intern_atom, ("CLIPBOARD", "UTF8_STRING", "TARGETS"))
        owner.set_selection_owner(clipboard, X.CurrentTime)
        link.sync()

        def answer():
            while (ask := link.next_event()).type != X.SelectionClear:
                if ask.type != X.SelectionRequest:
                    continue
                place = ask.property or ask.target
                if ask.target == targets:
                    ask.requestor.change_property(place, Xatom.ATOM, 32, [targets, utf8])
                elif ask.target == utf8:
                    ask.requestor.change_property(place, utf8, 8, text.encode())
                else:
                    place = X.NONE
                same = {name: getattr(ask, name) for name in ("time", "requestor", "selection", "target")}
                ask.requestor.send_event(event.SelectionNotify(property=place, **same))
                link.sync()

        threading.Thread(target=answer, daemon=True).start()
        return "ok"

    def shot(self, file):
        Path(file).parent.mkdir(parents=True, exist_ok=True)
        self.image().save(file)
        return file

    def catch_up(self):
        """While work goes on, the app looks into its catalog every 0.8 seconds."""
        return self.settle(self.frame(), 1)

    def stop(self):
        protocols, delete = map(self.display.intern_atom, ("WM_PROTOCOLS", "WM_DELETE_WINDOW"))
        data = (32, [delete, X.CurrentTime, 0, 0, 0])
        self.window.send_event(event.ClientMessage(window=self.window, client_type=protocols, data=data))
        self.display.sync()
        try:
            self.app.wait(15)
        except subprocess.TimeoutExpired:
            return "error: The window is still open after 15 seconds."
        self.close()

    def kill(self):
        self.app.kill()
        self.close()


def query(run, sql):
    catalog = sqlite3.connect((run / "data/reelign/reelign.sqlite").as_uri() + "?mode=ro", uri=True, timeout=5)
    with contextlib.closing(catalog):
        return catalog.execute(sql).fetchall()


def scanned(run):
    try:
        return bool(query(run, "SELECT 1 FROM library_roots"))
    except sqlite3.OperationalError:
        return False  # There is no catalog yet.


def uses_ai(run):
    settings = run / "data/reelign/workflow.json"
    return settings.exists() and json.loads(settings.read_text()).get("ai", False)


def table(run):
    with_ai, lines = uses_ai(run), []
    [(stopped,)] = query(run, "SELECT ai_stopped FROM preferences")
    if with_ai and stopped:
        lines.append(f"AI timing has stopped: {stopped}")
    columns = "path, state, error, ai, ai_error, results"
    titles = query(run, f"SELECT {columns} FROM editions ORDER BY path")
    for path, state, error, ai, ai_error, results in titles:
        about = [os.path.relpath(os.fsdecode(path), run / "media"), state, error]
        about += [ai and f"AI {ai}", ai_error] if with_ai else []
        lines.append(" | ".join(filter(None, about)))
        for result in json.loads(results or "[]"):
            by = " by AI" if result.get("ai") else ""
            lines.append(f"    {result['target']}: {json.dumps(result['verdict'])}{by} | {result['detail']}")
    return "\n".join(lines)


def working(run, goal):
    """Whether anything goes on by itself. Paused, blocked and missing titles wait for the user."""
    wanted = "SELECT 1 FROM editions WHERE unavailable = 0 AND id NOT IN (SELECT id FROM skipped_editions)"
    if query(run, f"{wanted} AND state IN ('queued', 'checking')"):
        return True
    if goal == "checked" or not uses_ai(run):
        return False
    waiting = "ai = 'waiting' AND (SELECT ai_stopped FROM preferences) IS NULL"
    return bool(query(run, f"{wanted} AND state = 'done' AND (ai = 'running' OR {waiting})"))


def until(run, goal="", minutes="10"):
    if goal not in ("checked", "done"):
        sys.exit("Say: until checked, or: until done")
    start, worked, late = time.monotonic(), False, False
    # A click may not have reached the catalog yet, so look for a second before believing that there is no work.
    while (busy := working(run, goal)) or not worked and time.monotonic() - start < 1:
        worked = worked or busy
        if not is_open(run):
            sys.exit(f"The app has ended. See {run / 'app.log'}")
        if late := time.monotonic() - start > float(minutes) * 60:
            break
        time.sleep(0.3)
    result = "Still working" if late else "No work left"
    print(f"{result} after {time.monotonic() - start:.1f} s", flush=True)
    if worked and not late:
        ask(run, "catch_up")
    print(table(run))
    sys.exit(3 if late else 0)


def serve(run, exe, *options):
    os.chdir(run)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit("The driver was told to end."))
    window = Window()
    try:
        window.open(run, exe, *options)
        with socket.socket(socket.AF_UNIX) as server:
            server.bind("socket")
            server.listen()
            server.settimeout(1)  # So that the display ends soon after the app.
            while window.app.poll() is None:
                with contextlib.suppress(OSError), server.accept()[0] as client:
                    client.settimeout(PATIENCE)
                    client.sendall(act(window, client.makefile().readline()).encode())
    finally:
        window.close()


def act(window, line):
    try:
        verb, *args = json.loads(line)
        if verb in WITH_NUMBERS:
            args = [round(float(number)) for number in args]
        answer = getattr(window, verb)(*args)
    except Exception as error:
        answer = f"error: {error}"
    code = window.app.poll()
    return answer if code is None else f"The app has ended with code {code}."


def connect(run):
    os.chdir(run)  # The path of a socket has to be short.
    link = socket.socket(socket.AF_UNIX)
    link.settimeout(PATIENCE)
    link.connect("socket")
    return link


def is_open(run):
    """Whether the driver answers. One that was killed leaves its socket behind."""
    with contextlib.suppress(OSError), connect(run):
        return True
    return False


def ask(run, *command):
    try:
        with connect(run) as link:
            link.sendall(json.dumps(command).encode() + b"\n")
            return link.makefile().read()
    except socket.timeout:
        sys.exit(f"No answer within {PATIENCE} seconds. To give up on this window: pkill -f '[s]erve {run} '")
    except OSError:
        sys.exit(f"{run.name} is not open. If it was, {run / 'app.log'} may say why it ended.")


def start(args):
    path = lambda text: Path(text).resolve()
    parser = argparse.ArgumentParser(prog="drive.py start")
    parser.add_argument("name")
    parser.add_argument("--media", type=path)
    parser.add_argument("--exe", type=path, default=ROOT / "target/debug/reelign")
    parser.add_argument("--size", type=lambda text: [int(side) for side in text.split("x")], default="1280x800")
    parser.add_argument("--languages")
    parser.add_argument("--checks", type=int)
    options = parser.parse_args(args)
    if missing := [tool for tool in ("Xvfb", "ffmpeg", "ffprobe") if not shutil.which(tool)]:
        sys.exit(f"Not found: {', '.join(missing)}. Install Xvfb and FFmpeg with your package manager.")
    if not options.exe.is_file():
        sys.exit(f"{options.exe} does not exist. Run: cargo build --locked -p reelign-ui")
    if not re.fullmatch(r"[\w-]+", options.name):
        sys.exit("A name can only have letters, digits, - and _.")
    run = RUNS / options.name
    if is_open(run):
        sys.exit(f"{options.name} is already open.")
    new = not (run / "media").exists()
    if new and not (options.media and options.media.is_dir()):
        sys.exit(f"There is no {options.name} yet. Give it a folder of videos with --media.")
    env = private(run)
    if new:
        # Copy what links lead to. Otherwise the app could write into the original folders.
        subprocess.run(["cp", "-rLT", "--reflink=auto", options.media, run / "copy"], check=True)
        (run / "copy").rename(run / "media")

    log = run / "app.log"
    (run / "socket").unlink(missing_ok=True)
    choices = json.dumps([options.size, options.languages, options.checks])
    command = [sys.executable, __file__, "serve", run, options.exe, choices]
    with open(log, "ab") as out:
        server = subprocess.Popen(
            command, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=out, start_new_session=True
        )
    end = time.monotonic() + 3 * PATIENCE  # Opening takes several steps, and a busy computer is slow at each.
    while not is_open(run):
        late = time.monotonic() > end
        if late:
            server.terminate()
            server.wait()
        if server.poll() is not None:
            within = f" within {3 * PATIENCE} seconds, so try again" if late else ""
            end_of_log = log.read_text(errors="replace")[-1000:]
            sys.exit(f"The app did not open{within}. The end of {log}:\n{end_of_log}")
        time.sleep(0.03)
    print(f"{options.name} is open" + ("." if new else " again, with the videos and settings it had."))


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    name, verb, *args = sys.argv[1:]
    if name == "serve":
        return serve(Path(verb), args[0], *json.loads(args[1]))
    if name == "start":
        return start([verb, *args])
    run = RUNS / name
    if verb == "until":
        return until(run, *args)
    if verb == "table":
        return print(table(run))
    if verb == "sql":
        return print("\n".join(map(str, query(run, *args))) or "(no rows)")
    if verb not in ACTIONS:
        sys.exit(f"There is no command {verb}. Without a command, drive.py explains itself.")
    if verb == "shot":
        args = [str(Path(file).resolve()) for file in args]
    if verb == "clip":
        args = [Path(file).read_text().rstrip("\n") for file in args]
    answer = ask(run, verb, *args)
    if answer.startswith("error"):
        sys.exit(answer)
    print(answer)


if __name__ == "__main__":
    try:
        main()
    except (sqlite3.Error, OSError) as error:
        sys.exit(f"error: {error}")
