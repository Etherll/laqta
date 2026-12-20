#!/usr/bin/env python3
"""Checks Laqta on several monitors in headless sway. Nothing shows on the desktop, and the user's
settings and session are not touched (scripts/sway-session.sh).

    scripts/multimon-sway.py <laqta binary> <layout> [--launches N] [--check NAME]... [--out DIR]

Each output gets a wallpaper in which a pixel's colour depends on its output and its position, so a
wrong monitor or a shifted area shows as a difference. What a capture should hold comes from grim.

Checks (all by default):
  overlay     every region overlay shows its own output (each of N launches), and the session starts
              on the focused output
  region      a drag on each output saves the pixels under it
  active      "Capture active monitor" takes the focused output, with no window on it
  fullscreen  "Capture entire screen" holds every output
  toast       a toast opens on the focused output, with the pointer on another
  record      a drawn area is recorded, its countdown and marks are on its output, and an area across
              two outputs is clipped to the larger part

Exit code: 0 all pass, 1 a check failed, 2 a program is missing or the session did not start.
Screenshots, recordings and logs of the run stay in the out folder (target/multimon/<layout>).
"""

import argparse
import json
import mmap
import os
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import time
from pathlib import Path

# name: [(mode, scale, transform, logical position)]
LAYOUTS = {
    "same": [((1920, 1080), 1, 0, (0, 0)), ((1920, 1080), 1, 0, (1920, 0))],
    "mixed": [((1920, 1080), 1, 0, (0, 0)), ((3840, 2160), 2, 0, (1920, 0))],
    "fractional": [((2560, 1440), 1.5, 0, (0, 0)), ((1920, 1080), 1, 0, (1707, 0))],
    "same-fractional": [((3840, 2160), 1.5, 0, (0, 0)), ((2560, 1440), 1.5, 0, (2560, 0))],
    "rotated": [((1920, 1080), 1, 0, (0, 0)), ((1920, 1080), 1, 90, (1920, 0))],
    "left": [((3840, 2160), 2, 0, (0, 0)), ((1920, 1080), 1, 0, (-1920, 0))],
    "above": [((1920, 1080), 1, 0, (0, 0)), ((1920, 1080), 1, 0, (0, -1080))],
    "offset": [((1920, 1080), 1, 0, (0, 0)), ((1920, 1080), 1, 0, (1920, 300))],
    "three": [((1920, 1080), 1, 0, (0, 0)), ((1920, 1080), 1, 0, (1920, 0)), ((3840, 2160), 2, 0, (3840, 0))],
}
CHECKS = ["overlay", "region", "active", "fullscreen", "toast", "record"]
PROGRAMS = ["sway", "swaymsg", "grim", "wtype", "ffmpeg", "gnome-keyring-daemon", "dbus-run-session"]
RECORD_PROGRAMS = ["pipewire", "wireplumber", "/usr/lib/xdg-desktop-portal-wlr"]
PORTAL_WLR = "/usr/lib/xdg-desktop-portal-wlr"


def missing(programs):
    return [p for p in programs if not (shutil.which(p) or Path(p).exists())]


class Output:
    def __init__(self, index, mode, scale, transform, at):
        self.index, self.name, self.mode, self.scale, self.transform = index, f"HEADLESS-{index + 1}", mode, scale, transform
        self.pixels = mode[::-1] if transform % 180 else mode
        self.x, self.y = at
        self.w, self.h = (int(v / scale) for v in self.pixels)

    def config(self):
        w, h = self.mode
        return f"output {self.name} resolution {w}x{h} position {self.x} {self.y} scale {self.scale} transform {self.transform or 'normal'}"


# ---------------------------------------------------------------------------------------------------
# A small Wayland client: wallpapers and a virtual pointer, so no extra package is needed.


class Wayland:
    LAYER_BACKGROUND = 0

    def __init__(self, outputs):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.connect(os.path.join(os.environ["XDG_RUNTIME_DIR"], os.environ["WAYLAND_DISPLAY"]))
        self.next_id, self.buffer, self.handlers, self.globals = 2, b"", {1: self.display_event}, []
        registry = self.new(lambda op, body: self.globals.append(self.parse_global(body)) if op == 0 else None)
        self.send(1, 1, struct.pack("<I", registry))
        self.registry = registry
        self.sync()
        one = lambda name: next(g for g in self.globals if g[1] == name)
        self.compositor = self.bind(one("wl_compositor"), 4)
        self.shm = self.bind(one("wl_shm"), 1)
        self.layer_shell = self.bind(one("zwlr_layer_shell_v1"), 1)
        self.viewporter = self.bind(one("wp_viewporter"), 1)
        self.screencopy = self.bind(one("zwlr_screencopy_manager_v1"), 1)
        manager = self.bind(one("zwlr_virtual_pointer_manager_v1"), 1)
        self.outputs_by_name = {}
        for g in [g for g in self.globals if g[1] == "wl_output"]:
            self.bind_output(g)
        self.pointer = self.new()
        self.send(manager, 0, struct.pack("<II", 0, self.pointer))
        self.sync()
        # The whole desktop: the pointer's absolute positions are measured in it.
        self.left, self.top = min(o.x for o in outputs), min(o.y for o in outputs)
        self.extent = (max(o.x + o.w for o in outputs) - self.left, max(o.y + o.h for o in outputs) - self.top)
        self.walls = [self.wall(o) for o in outputs]
        self.sync()

    def new(self, handler=None):
        id, self.next_id = self.next_id, self.next_id + 1
        self.handlers[id] = handler or (lambda op, body: None)
        return id

    def send(self, target, opcode, body=b"", fds=()):
        data = struct.pack("<II", target, (8 + len(body)) << 16 | opcode) + body
        if fds:
            socket.send_fds(self.sock, [data], list(fds))
        else:
            self.sock.sendall(data)

    @staticmethod
    def string(text):
        raw = text.encode() + b"\0"
        return struct.pack("<I", len(raw)) + raw + b"\0" * (-len(raw) % 4)

    @staticmethod
    def parse_global(body):
        name, size = struct.unpack_from("<II", body)
        version = struct.unpack_from("<I", body, 8 + (size + 3) // 4 * 4)[0]
        return name, body[8 : 8 + size - 1].decode(), version

    def display_event(self, opcode, body):
        if opcode == 0:
            target, code, size = struct.unpack_from("<III", body)
            raise RuntimeError(f"wayland error {code} on {target}: {body[12:12 + size - 1].decode()}")

    def bind(self, g, version, handler=None):
        id = self.new(handler)
        version = min(version, g[2])
        self.send(self.registry, 0, struct.pack("<I", g[0]) + self.string(g[1]) + struct.pack("<II", version, id))
        return id

    def bind_output(self, g):
        box = []

        def event(opcode, body):
            if opcode == 4:
                size = struct.unpack_from("<I", body)[0]
                self.outputs_by_name[body[4 : 4 + size - 1].decode()] = box[0]

        box.append(self.bind(g, 4, event))

    def sync(self):
        done = []
        self.send(1, 0, struct.pack("<I", self.new(lambda op, body: done.append(1))))
        while not done:
            data = self.sock.recv(65536)
            if not data:
                raise RuntimeError("the compositor closed the connection")
            self.buffer += data
            while len(self.buffer) >= 8:
                target, word = struct.unpack_from("<II", self.buffer)
                if len(self.buffer) < word >> 16:
                    break
                body, self.buffer = self.buffer[8 : word >> 16], self.buffer[word >> 16 :]
                self.handlers.get(target, lambda op, body: None)(word & 0xFFFF, body)

    def make_buffer(self, pixels):
        import numpy as np

        h, w = pixels.shape[:2]
        bgrx = np.zeros((h, w, 4), np.uint8)
        bgrx[..., :3] = pixels[..., ::-1]
        fd = os.memfd_create("wallpaper")
        os.ftruncate(fd, bgrx.nbytes)
        with mmap.mmap(fd, bgrx.nbytes) as m:
            m.write(bgrx.tobytes())
        pool, buffer = self.new(), self.new()
        self.send(self.shm, 0, struct.pack("<Ii", pool, bgrx.nbytes), [fd])
        self.send(pool, 0, struct.pack("<IiiiiI", buffer, 0, w, h, w * 4, 1))
        os.close(fd)
        return buffer

    def wall(self, output):
        import numpy as np

        surface, layer, viewport = self.new(), [], self.new()
        self.send(self.compositor, 0, struct.pack("<I", surface))
        self.send(self.viewporter, 1, struct.pack("<II", viewport, surface))

        def event(opcode, body):
            if opcode == 0:
                serial, w, h = struct.unpack("<III", body)
                self.send(layer[0], 6, struct.pack("<I", serial))
                self.send(viewport, 2, struct.pack("<ii", w, h))

        layer.append(self.new(event))
        self.send(
            self.layer_shell,
            0,
            struct.pack("<IIII", layer[0], surface, self.outputs_by_name[output.name], self.LAYER_BACKGROUND) + self.string("wallpaper"),
        )
        self.send(layer[0], 1, struct.pack("<I", 15))  # all four edges
        self.send(layer[0], 2, struct.pack("<i", -1))
        self.send(surface, 6)
        self.sync()
        w, h = output.pixels
        black = np.zeros((h, w, 3), np.uint8)
        return surface, self.make_buffer(pattern(output)), self.make_buffer(black)

    def shot(self, output):
        """The pixels of an output that is not turned, as they are. grim resamples at a fractional scale."""
        import numpy as np

        told = {}
        frame = self.new(lambda op, body: told.setdefault(("buffer", "flags", "ready", "failed")[op], body))
        self.send(self.screencopy, 0, struct.pack("<IiI", frame, 0, self.outputs_by_name[output.name]))
        self.sync()
        form, w, h, stride = struct.unpack("<IIII", told["buffer"])
        blue_first = {0: True, 1: True, 0x34324241: False, 0x34324258: False}[form]  # ARGB, XRGB, ABGR, XBGR
        fd = os.memfd_create("shot")
        os.ftruncate(fd, stride * h)
        pool, buffer = self.new(), self.new()
        self.send(self.shm, 0, struct.pack("<Ii", pool, stride * h), [fd])
        self.send(pool, 0, struct.pack("<IiiiiI", buffer, 0, w, h, stride, form))
        self.send(frame, 0, struct.pack("<I", buffer))
        while "ready" not in told:
            if "failed" in told:
                raise RuntimeError(f"no picture of {output.name}")
            self.sync()
            time.sleep(0.002)
        with mmap.mmap(fd, stride * h) as m:
            rows = np.frombuffer(m.read(), np.uint8).reshape(h, stride // 4, 4)[:, :w]
        os.close(fd)
        for target, destroy in ((frame, 1), (buffer, 0), (pool, 1)):
            self.send(target, destroy)
        if struct.unpack("<I", told.get("flags", bytes(4)))[0] & 1:
            rows = rows[::-1]
        return np.ascontiguousarray(rows[..., 2::-1] if blue_first else rows[..., :3])

    def show(self, patterned):
        for surface, pattern_buffer, black in self.walls:
            self.send(surface, 1, struct.pack("<Iii", pattern_buffer if patterned else black, 0, 0))
            self.send(surface, 9, struct.pack("<iiii", 0, 0, 1 << 30, 1 << 30))
            self.send(surface, 6)
        self.sync()
        time.sleep(0.15)

    def move(self, x, y):
        at = [round(v) for v in (x - self.left, y - self.top)]
        self.send(self.pointer, 1, struct.pack("<IIIII", self.now(), *at, *self.extent))
        self.send(self.pointer, 4)
        self.sync()

    def button(self, down):
        self.send(self.pointer, 2, struct.pack("<III", self.now(), 0x110, int(down)))
        self.send(self.pointer, 4)
        self.sync()

    @staticmethod
    def now():
        return int(time.monotonic() * 1000) & 0xFFFFFFFF

    def drag(self, start, end):
        self.move(start[0] - 3, start[1] - 3)
        self.move(*start)
        time.sleep(0.1)
        self.button(True)
        for i in range(1, 11):
            self.move(start[0] + (end[0] - start[0]) * i / 10, start[1] + (end[1] - start[1]) * i / 10)
            time.sleep(0.02)
        time.sleep(0.1)
        self.button(False)


def pattern(output):
    """Blocks of 16 pixels with their own colour, and a ramp inside each. Blue names the output."""
    import numpy as np

    w, h = output.pixels
    blocks = np.random.default_rng(output.index + 1).integers(32, 192, (h // 16 + 1, w // 16 + 1, 2))
    y, x = np.mgrid[0:h, 0:w]
    out = np.zeros((h, w, 3), np.uint8)
    out[..., 0] = blocks[y // 16, x // 16, 0] + x % 16 * 2
    out[..., 1] = blocks[y // 16, x // 16, 1] + y % 16 * 2
    out[..., 2] = 60 + 80 * output.index
    return out


def named_output(image):
    """The output whose blue most of the picture has, or None."""
    import numpy as np

    blue = image[..., 2].astype(int)
    shares = [float(np.mean(np.abs(blue - (60 + 80 * i)) <= 12)) for i in range(3)]
    best = int(np.argmax(shares))
    return best if shares[best] > 0.5 else None


# ---------------------------------------------------------------------------------------------------


class Failure(Exception):
    pass


class Run:
    def __init__(self, args, outputs, out):
        self.binary, self.outputs, self.out, self.launches = args.binary, outputs, out, args.launches
        self.home = Path(os.environ["HOME"])
        self.pictures = self.home / "shots"
        self.app, self.log, self.results, self.helpers, self.portal = None, None, [], [], None
        self.failed_shots = 0
        # The logical sizes as the compositor rounds them.
        rects = {o["name"]: o["rect"] for o in json.loads(self.swaymsg("-r", "-t", "get_outputs"))}
        for o in outputs:
            o.x, o.y, o.w, o.h = (rects[o.name][k] for k in ("x", "y", "width", "height"))
        self.way = Wayland(outputs)
        self.way.show(True)
        self.expected = [self.grim(o) for o in outputs]
        for o, shot in zip(outputs, self.expected):
            if shot.shape[:2][::-1] != o.pixels or named_output(shot) != o.index:
                raise RuntimeError(f"the wallpaper of {o.name} is not on it: {shot.shape}")

    # --- results

    def result(self, check, ok, detail=""):
        self.results.append((check, ok))
        print(f"{'PASS' if ok else 'FAIL'}  {check}{'  ' + detail if detail else ''}", flush=True)

    def keep(self, name, image):
        from PIL import Image

        Image.fromarray(image).save(self.out / f"{name}.png")

    # --- the session

    def swaymsg(self, *args):
        return subprocess.run(["swaymsg", *args], check=True, capture_output=True, text=True).stdout

    def focus(self, output):
        self.swaymsg("focus", "output", output.name)

    def grim(self, output):
        import numpy as np

        if output.scale % 1 and not output.transform:
            return self.way.shot(output)
        raw = subprocess.run(["grim", "-t", "ppm", "-o", output.name, "-"], check=True, capture_output=True).stdout
        head = re.match(rb"P6\s+(\d+)\s+(\d+)\s+255\s", raw)
        w, h = int(head[1]), int(head[2])
        return np.frombuffer(raw, np.uint8, w * h * 3, head.end()).reshape(h, w, 3)

    def centre(self, output):
        return output.x + output.w // 2, output.y + output.h // 2

    def other(self, output):
        return self.outputs[(output.index + 1) % len(self.outputs)]

    # --- the app

    def start(self, *args, capture=None, region=None, recording=None, toast=False):
        self.stop()
        data = self.home / ".local/share/Laqta"
        shutil.rmtree(data, ignore_errors=True)
        shutil.rmtree(self.pictures, ignore_errors=True)
        data.mkdir(parents=True)
        plain = {
            "show_tools_after_select": False,
            "show_mode_bar": False,
            "snap_to_windows": False,
            "detect_regions": False,
            "show_magnifier": False,
            "show_info": False,
            "dim_alpha": 0,
        }
        settings = {
            "version": 2,
            "screenshots_dir": str(self.pictures),
            "disable_hotkeys": True,
            "check_updates": False,
            "defaults": {
                "after_capture": "SAVE_IMAGE_TO_FILE",
                "general": {"show_toast": toast, "toast": {"duration_ms": 4000}},
                "capture": {"region": plain | (region or {})} | (capture or {}),
                "recording": recording or {},
            },
        }
        (data / "settings.json").write_text(json.dumps(settings))
        self.log = self.out / "laqta.log"
        env = os.environ | {"RUST_LOG": "info,laqta::perf=debug", "NO_COLOR": "1"}
        self.app = subprocess.Popen([self.binary, "-silent", *args], stdout=self.log.open("w"), stderr=subprocess.STDOUT, env=env)

    def stop(self):
        if self.app:
            self.app.terminate()
            try:
                self.app.wait(5)
            except subprocess.TimeoutExpired:
                self.app.kill()
                self.app.wait()
        self.app = None

    def read_log(self):
        return re.sub(r"\x1b\[[0-9;]*m", "", self.log.read_text(errors="replace"))

    def wait(self, what, test, seconds=15.0):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            if self.app and self.app.poll() is not None:
                raise Failure(f"Laqta ended (code {self.app.returncode}) while waiting for {what}")
            value = test()
            if value:
                return value
            time.sleep(0.05)
        raise Failure(f"no {what} in {seconds:.0f} s")

    def logged(self, text, times=1, seconds=15.0):
        self.wait(f"'{text}' in the log", lambda: self.read_log().count(text) >= times, seconds)

    def ready(self):
        """Waits until the running copy takes requests and has no window: without a tray it opens its
        main window, which would be the focused one."""
        self.wait("main window", self.main_windows)
        self.swaymsg('[app_id=".*"] kill')
        self.wait("closed main window", lambda: not self.main_windows())

    def main_windows(self):
        return '"app_id": "' in self.swaymsg("-t", "get_tree")

    def action(self, name):
        # Not waited for: a capture answers only when it has ended.
        self.helpers.append(subprocess.Popen([self.binary, "--action", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))

    def wait_overlay(self):
        """Every overlay window has drawn. The frames were taken before that."""
        drawn = lambda: sum('first frame kind="overlay"' in line for line in self.read_log().splitlines())
        self.wait("overlay on every output", lambda: drawn() >= len(self.outputs))
        time.sleep(0.2)  # the next frame, with the hover and the magnifier

    def saved(self, suffix):
        def found():
            if failed := re.search(r"(Recording)?(?<!Step)Failed \{.*", self.read_log()):
                raise Failure(failed[0][:300])
            files = [p for p in self.pictures.rglob(f"*{suffix}") if p.stat().st_size]
            return files[0] if files and "Saved {" in self.read_log() else None

        path = self.wait(f"saved {suffix}", found, 30)
        kept = self.out / f"last{suffix}"
        shutil.copy(path, kept)
        return kept

    def saved_image(self):
        import numpy as np
        from PIL import Image

        return np.asarray(Image.open(self.saved(".png")).convert("RGB"))

    def compare(self, check, image, expected, owner):
        """Exact in size and pixels. A failure says which output the picture shows."""
        import numpy as np

        if image.shape == expected.shape and np.array_equal(image, expected):
            return self.result(check, True)
        size = lambda a: f"{a.shape[1]}x{a.shape[0]}"
        shown = named_output(image)
        detail = f"got {size(image)}, want {size(expected)}; shows {self.outputs[shown].name if shown is not None else 'no single output'}"
        if image.shape == expected.shape:
            detail += f"; {np.mean(np.any(image != expected, axis=2)):.1%} of the pixels differ"
        detail += f" (want {owner.name})" if owner else ""
        self.keep(check.replace(":", "-").replace(" ", "-") + "-got", image)
        self.keep(check.replace(":", "-").replace(" ", "-") + "-want", expected)
        self.result(check, False, detail)

    # --- checks

    def overlay(self):
        import numpy as np

        swaps, inexact, errors = 0, 0, []
        for n in range(self.launches):
            self.way.show(True)
            self.start("--action", "rectangle-region")
            try:
                self.wait_overlay()
            except Failure as e:
                errors.append(str(e))
                continue
            # From here on only the overlay still has the pattern.
            self.way.show(False)
            shots = [self.grim(o) for o in self.outputs]
            shown = [named_output(s) for s in shots]
            if shown != [o.index for o in self.outputs]:
                swaps += 1
                if swaps == 1:
                    for o, s in zip(self.outputs, shots):
                        self.keep(f"overlay-{o.name}", s)
            # The hint at the top of one overlay covers a little of it.
            elif not all(s.shape == e.shape and np.mean(np.any(s != e, axis=2)) < 0.02 for s, e in zip(shots, self.expected)):
                inexact += 1
                for o, s in zip(self.outputs, shots):
                    self.keep(f"overlay-inexact-{o.name}", s)
        self.stop()
        self.way.show(True)
        self.result("overlay:output", not swaps and not errors, f"{swaps} wrong in {self.launches} launches" + "".join(f"; {e}" for e in errors[:1]))
        self.result("overlay:pixels", not inexact, f"{inexact} not pixel for pixel" if inexact else "")
        # The magnifier shows where the session's pointer is before the user moves it.
        for o in self.outputs:
            self.way.move(*self.centre(o))
            self.focus(o)
            self.start(region={"show_magnifier": True})
            self.ready()
            self.action("rectangle-region")
            self.wait_overlay()
            shots = [self.grim(p) for p in self.outputs]
            own = [named_output(s) == p.index for p, s in zip(self.outputs, shots)]
            changed = [p.name for p, s, e in zip(self.outputs, shots, self.expected) if s.shape != e.shape or np.mean(np.any(s != e, axis=2)) > 0.0005]
            if all(own):
                self.result(f"overlay:start on {o.name}", changed == [o.name], f"magnifier on {', '.join(changed) or 'no output'}")
            else:
                self.result(f"overlay:start on {o.name}", False, "cannot tell: the overlays are swapped")
        self.stop()

    def area(self, output, size=(600, 400)):
        """A rectangle inside the output, as logical corners and as pixels of the output. Its edges are
        whole pixels at every scale of the layouts (multiples of 4)."""
        x, y = output.w // 4 // 4 * 4, output.h // 4 // 4 * 4
        w, h = min(size[0], output.w // 2 // 4 * 4), min(size[1], output.h // 2 // 4 * 4)
        pixels = tuple(round(v * output.scale) for v in (x, y, w, h))
        return (output.x + x, output.y + y), (output.x + x + w, output.y + y + h), pixels

    def region(self):
        for o in self.outputs:
            start, end, (x, y, w, h) = self.area(o)
            self.start()
            self.ready()
            self.action("rectangle-region")
            self.wait_overlay()
            self.way.drag(start, end)
            # The pixel under the pointer at the end belongs to the selection.
            self.compare(f"region on {o.name}", self.saved_image(), self.expected[o.index][y : y + h + 1, x : x + w + 1], o)
        self.stop()

    def active(self):
        for o in self.outputs:
            self.way.move(*self.centre(self.other(o)))
            self.focus(o)
            self.start()
            self.ready()
            self.action("active-monitor")
            image = self.saved_image()
            self.result(f"active:output {o.name}", named_output(image) == o.index, "" if named_output(image) == o.index else "another output was captured")
            self.compare(f"active:pixels {o.name}", image, self.expected[o.index], o)
        self.stop()

    def fullscreen(self):
        import numpy as np

        self.start()
        self.ready()
        self.action("print-screen")
        image = self.saved_image()
        self.stop()
        # Every output at the largest scale, with the nearest pixel, measured between pixel centres.
        nearest = lambda size, source: (2 * np.arange(size) + 1) * source // (2 * size)
        # A half rounds up, as in Laqta. Python's own round takes it to the even number.
        whole = lambda value: int(value + 0.5)
        largest = max(o.scale for o in self.outputs)
        left, top = min(o.x for o in self.outputs), min(o.y for o in self.outputs)
        places = []
        for o, shot in zip(self.outputs, self.expected):
            same = o.scale == largest
            w, h = o.pixels if same else (whole(o.w * largest), whole(o.h * largest))
            places.append((whole((o.x - left) * largest), whole((o.y - top) * largest), w, h, shot))
        want = np.zeros((max(p[1] + p[3] for p in places), max(p[0] + p[2] for p in places), 3), np.uint8)
        for x, y, w, h, shot in places:
            want[y : y + h, x : x + w] = shot[nearest(h, shot.shape[0])[:, None], nearest(w, shot.shape[1])]
        self.compare("fullscreen", image, want, None)

    def lit(self):
        """The outputs something is drawn on, with the black wallpaper up."""
        return [o.name for o in self.outputs if self.grim(o).any()]

    def toast(self):
        self.way.show(False)
        try:
            for o in self.outputs:
                self.way.move(*self.centre(self.other(o)))
                self.focus(o)
                self.start(toast=True)
                self.ready()
                self.action("active-window")  # no window: the failure is told in a toast
                try:
                    where = self.wait("toast", self.lit, 8)
                except Failure:
                    self.action("print-screen")
                    where = self.wait("toast", self.lit, 10)
                self.result(f"toast on {o.name}", where == [o.name], f"opened on {', '.join(where)}")
        finally:
            self.stop()
            self.way.show(True)

    # --- recording

    def share(self, output):
        """The portal shares this output without asking."""
        config = Path(os.environ["XDG_CONFIG_HOME"]) / "xdg-desktop-portal-wlr/config"
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text(f"[screencast]\nchooser_type=none\noutput_name={output.name}\nmax_fps=30\n")
        if self.portal:
            self.portal.terminate()
            self.portal.wait()
        log = (self.out / "portal.log").open("a")
        self.portal = subprocess.Popen([PORTAL_WLR, "-r", "-l", "INFO"], stdout=log, stderr=log)
        time.sleep(0.5)

    def changed(self, output):
        """The box of what is drawn over the output's wallpaper, in logical pixels of the output."""
        import numpy as np

        ys, xs = np.nonzero(np.any(self.grim(output) != self.expected[output.index], axis=2))
        return (xs.min() / output.scale, ys.min() / output.scale, (xs.max() + 1) / output.scale, (ys.max() + 1) / output.scale) if len(xs) else None

    def windows(self):
        return {o.name: box for o in self.outputs if (box := self.changed(o))}

    def record_drag(self, start, end):
        """Records the dragged area. Gives the outputs with a window in the countdown and while recording, and a frame."""
        import numpy as np
        from PIL import Image

        self.start(recording={"countdown_secs": 2, "fixed_duration_secs": 3, "show_cursor": False})
        self.ready()
        self.action("screen-recorder")
        self.wait_overlay()
        self.way.drag(start, end)
        self.logged("RecordingCountdown")
        time.sleep(0.4)
        countdown = self.windows()
        self.logged("RecordingStarted", seconds=20)
        time.sleep(1.0)
        marks = self.windows()
        video = self.saved(".mp4")
        frame = self.out / "frame.png"
        subprocess.run(["ffmpeg", "-v", "error", "-y", "-ss", "1.5", "-i", video, "-frames:v", "1", frame], check=True)
        return countdown, marks, np.asarray(Image.open(frame).convert("RGB"))

    def compare_video(self, check, image, output, x, y, w, h):
        """The size must match. The position may be off by 2 pixels, the colour by what the encoder changes."""
        import numpy as np

        if image.shape[:2] != (h, w):
            self.keep(check.replace(" ", "-"), image)
            return self.result(check, False, f"got {image.shape[1]}x{image.shape[0]}, want {w}x{h}")
        best = None
        inner = image[8:-8, 8:-8].astype(int)
        for dy in range(-2, 3):
            for dx in range(-2, 3):
                part = self.expected[output.index][y + dy + 8 : y + dy + h - 8, x + dx + 8 : x + dx + w - 8]
                if part.shape == inner.shape:
                    off = float(np.mean(np.abs(part - inner)))
                    best = min(best or (off, dx, dy), (off, dx, dy))
        ok = best is not None and best[0] < 12
        if not ok:
            self.keep(check.replace(" ", "-"), image)
        self.result(check, ok, f"mean difference {best[0]:.1f} at {best[1]},{best[2]}" if best else "outside the output")

    def record(self):
        if gone := missing(RECORD_PROGRAMS):
            print(f"missing: {', '.join(gone)}", file=sys.stderr)
            sys.exit(2)
        self.stop()
        subprocess.run(["dbus-update-activation-environment", "WAYLAND_DISPLAY", "SWAYSOCK", "XDG_CURRENT_DESKTOP"], check=True)
        # A portal an earlier check started found no screen sharing. The next copy of Laqta starts a new one.
        ask = ["dbus-send", "--session", "--print-reply=literal", "--dest=org.freedesktop.DBus", "/org/freedesktop/DBus"]
        owner = subprocess.run(
            [*ask, "org.freedesktop.DBus.GetConnectionUnixProcessID", "string:org.freedesktop.portal.Desktop"], capture_output=True, text=True
        )
        if pid := re.search(r"uint32 (\d+)", owner.stdout):
            os.kill(int(pid[1]), signal.SIGTERM)
        log = (self.out / "pipewire.log").open("w")
        self.helpers.append(subprocess.Popen(["pipewire"], stdout=log, stderr=log))
        self.wait("PipeWire", lambda: (Path(os.environ["XDG_RUNTIME_DIR"]) / "pipewire-0").exists())
        # Only its policies: the machine's sound devices stay the user's.
        self.helpers.append(subprocess.Popen(["wireplumber", "-p", "policy"], stdout=log, stderr=log))
        for o in self.outputs:
            self.guard(f"record on {o.name}", lambda: self.record_on(o))
        if pair := self.neighbours():
            self.guard("record across", lambda: self.record_across(*pair))
        self.stop()

    def record_on(self, o):
        self.way.move(*self.centre(self.other(o)))
        self.focus(self.other(o))
        self.share(o)
        start, end, (x, y, w, h) = self.area(o)
        countdown, marks, image = self.record_drag(start, end)
        self.result(f"record:countdown on {o.name}", list(countdown) == [o.name], f"shown on {', '.join(countdown) or 'no output'}")
        self.result(f"record:marks on {o.name}", self.around(marks, o, start, end), f"drawn at {marks}")
        self.compare_video(f"record:pixels on {o.name}", image, o, x, y, w, h)

    @staticmethod
    def around(marks, o, start, end):
        """The marks are on this output only, and just outside the area on its left, top and right (the bar is below)."""
        if list(marks) != [o.name]:
            return False
        left, top, right, bottom = marks[o.name]
        x0, y0, x1, y1 = start[0] - o.x, start[1] - o.y, end[0] - o.x, end[1] - o.y
        return abs(left - x0) <= 8 and abs(top - y0) <= 8 and abs(right - x1) <= 8 and bottom >= y1

    def neighbours(self):
        """Two outputs of one scale that touch, the second right of or below the first, and where."""
        for a in self.outputs:
            for b in self.outputs:
                if a is b or a.scale != b.scale:
                    continue
                if a.x + a.w == b.x and min(a.y + a.h, b.y + b.h) - max(a.y, b.y) > 500:
                    y = max(a.y, b.y) + 100
                    return b, (b.x - 200, y), (b.x + 600, y + 400), (0, y - b.y, 600, 400)
                if a.y + a.h == b.y and min(a.x + a.w, b.x + b.w) - max(a.x, b.x) > 700:
                    x = max(a.x, b.x) + 100
                    return b, (x, b.y - 200), (x + 600, b.y + 400), (x - b.x, 0, 600, 400)
        return None

    def record_across(self, b, start, end, pixels):
        self.share(b)
        _, marks, image = self.record_drag(start, end)
        self.compare_video("record:across", image, b, *(round(v * b.scale) for v in pixels))
        told = "recording area" in self.read_log()
        self.result("record:across message", told, "" if told else "no 'recording area' step in the log")

    # ---

    def guard(self, name, check):
        try:
            check()
        except Failure as e:
            self.failed_shots += 1
            shutil.copy(self.log, self.out / f"failed-{self.failed_shots}.log")
            self.result(name, False, str(e))

    def close(self):
        self.stop()
        for p in [self.portal, *reversed(self.helpers)]:
            if p:
                p.terminate()


def inside(args, outputs, out):
    run = Run(args, outputs, out)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
    try:
        for name in args.check or CHECKS:
            run.guard(name, getattr(run, name))
    finally:
        run.close()
    failed = [name for name, ok in run.results if not ok]
    print(f"{len(run.results) - len(failed)} passed, {len(failed)} failed on '{args.layout}'")
    return 1 if failed else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("binary")
    parser.add_argument("layout", choices=LAYOUTS)
    parser.add_argument("--launches", type=int, default=3, help="launches of the overlay check (default 3)")
    parser.add_argument("--check", action="append", choices=CHECKS)
    parser.add_argument("--out")
    args = parser.parse_args()
    outputs = [Output(i, *o) for i, o in enumerate(LAYOUTS[args.layout])]
    root = Path(__file__).resolve().parent
    out = Path(args.out or root.parent / "target/multimon" / args.layout).resolve()
    if os.environ.get("LAQTA_MULTIMON_SESSION"):
        return inside(args, outputs, out)

    gone = missing([*PROGRAMS, args.binary])
    for module in ("numpy", "PIL"):
        try:
            __import__(module)
        except ImportError:
            gone.append(f"python {module}")
    if gone:
        print(f"missing: {', '.join(gone)}", file=sys.stderr)
        return 2
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    lines = [o.config() for o in outputs]
    lines += [f"workspace {o.index + 1} output {o.name}" for o in outputs]
    lines += ["default_border none", "focus_follows_mouse no", "mouse_warping none", "workspace 1"]
    (out / "sway.conf").write_text("\n".join(lines) + "\n")
    command = [root / "sway-session.sh", out, str(len(outputs)), sys.executable, __file__, Path(args.binary).resolve(), args.layout]
    command += ["--launches", str(args.launches), "--out", out, *(a for c in args.check or [] for a in ("--check", c))]
    with (out / "session.log").open("w") as log:
        return subprocess.run(command, env=os.environ | {"LAQTA_MULTIMON_SESSION": "1"}, stderr=log).returncode


if __name__ == "__main__":
    sys.exit(main())
