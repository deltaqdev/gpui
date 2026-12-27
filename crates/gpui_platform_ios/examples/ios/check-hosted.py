"""Drives gpui's hosted iOS example: push, touch, rotate, home and back in, go back, lay out twice at once.

Build the example first, and run both from the root of the repository:

    crates/gpui_platform_ios/examples/ios/build-simulator.sh hosted
    UDID=<booted simulator> SIMDRIVE=<driver> OUT=<directory> \\
        python3 crates/gpui_platform_ios/examples/ios/check-hosted.py

The driver is a program called as `$SIMDRIVE $UDID [--held left|right] <command>`, with the commands
`tap X Y`, `tap --label TEXT`, `rotate left|portrait` and `home`. APP names another app bundle.

It reads the state lines that the example prints once a second, and saves a picture per step in $OUT.
The exit code is 0 only if every step passes.
"""
import os
import re
import subprocess
import sys
import time

UDID, SIMDRIVE = os.environ["UDID"], os.environ["SIMDRIVE"]
# Not under /var: the simulator's apps cannot write their log there.
OUT = os.path.abspath(os.environ["OUT"])
os.makedirs(OUT, exist_ok=True)
APP = os.environ.get("APP", "target/gpui-ios-example/GPUIIosExample.app")
BUNDLE = "dev.zed.gpui-ios-hosted-example"
LOG = f"{OUT}/hosted.log"
LINE = re.compile(r"state: (Screen \d+|Upper|Lower) (\w+) active=(\w+) size=Size \{ (\d+)\S* × (\d+)\S* \}.* taps=(\d+) ")
failed = []


def simctl(*words, **env):
    return subprocess.run(["xcrun", "simctl", *words], env={**os.environ, **env}, capture_output=True, text=True)


held = []


def drive(*words):
    done = subprocess.run([SIMDRIVE, UDID, *held, *map(str, words)], capture_output=True, text=True)
    if done.returncode:
        print("  driver:", " ".join(map(str, words)), (done.stdout + done.stderr).strip()[:200])


def screens(after):
    """The newest state of each screen printed after this many bytes of the log."""
    with open(LOG, encoding="utf-8", errors="replace") as log:
        log.seek(after)
        found = {}
        for name, state, active, width, height, taps in LINE.findall(log.read()):
            found[name] = dict(state=state, active=active == "true", size=(int(width), int(height)), taps=int(taps))
        return found


def said(text):
    with open(LOG, encoding="utf-8", errors="replace") as log:
        return text in log.read()


steps = 0


def step(name, act, holds):
    """Does something, then waits until the state lines printed since say what they should."""
    global steps
    steps += 1
    act()
    time.sleep(1)
    after, end, seen = os.path.getsize(LOG), time.time() + 12, {}
    while time.time() < end:
        time.sleep(0.4)
        seen = screens(after)
        if seen and holds(seen):
            break
    else:
        failed.append(name)
    print(("ok    " if name not in failed else "FAIL  ") + name, seen)
    picture = f"{OUT}/{steps:02}-{name.replace(' ', '-')}.png"
    simctl("io", UDID, "screenshot", picture)
    return picture


def lower_half(picture):
    """The pixels of the lower surface, without the clock and the button above it."""
    bitmap = picture.replace(".png", ".bmp")
    subprocess.run(["sips", "-s", "format", "bmp", picture, "--out", bitmap], check=True, capture_output=True)
    with open(bitmap, "rb") as file:
        data = file.read()
    os.remove(bitmap)
    start, width, height, depth = (int.from_bytes(data[at:at + size], "little", signed=True)
                                   for at, size in ((10, 4), (18, 4), (22, 4), (28, 2)))
    row = (width * depth + 31) // 32 * 4
    rows = [data[start + y * row:start + (y + 1) * row] for y in range(abs(height))]
    # Bitmaps are stored from the bottom up, unless the height is negative.
    rows = rows[::-1] if height > 0 else rows
    return rows[len(rows) * 6 // 10:len(rows) * 9 // 10]


def rotate(to):
    """Each driver session is new and has to be told how the device is held."""
    drive("rotate", to)
    held[:] = [] if to == "portrait" else ["--held", to]


def pid():
    listed = simctl("spawn", UDID, "launchctl", "list").stdout
    return next((line.split()[0] for line in listed.splitlines() if BUNDLE in line), None)


def live(seen, screen, taps, upright=True):
    s = seen.get(screen)
    return bool(s and s["state"] == "Live" and s["active"] and s["taps"] == taps and (s["size"][0] < s["size"][1]) == upright)


def away():
    drive("home")
    time.sleep(2)
    simctl("launch", UDID, BUNDLE)


def tap(count):
    return lambda: drive("tap", "--label", f"Taps: {count}")


simctl("install", UDID, APP)
open(LOG, "w").close()
step("launch", lambda: simctl("launch", f"--stdout={LOG}", f"--stderr={LOG}", "--terminate-running-process", UDID, BUNDLE,
     SIMCTL_CHILD_HOSTED_EXAMPLE_LOG="1", SIMCTL_CHILD_HOSTED_EXAMPLE_LAYOUT_TWICE="1"), lambda s: live(s, "Screen 1", 0))
started = pid()
step("push", lambda: drive("tap", "--label", "Push"), lambda s: live(s, "Screen 2", 0) and s["Screen 1"]["state"] == "Frozen")
step("tap", tap(0), lambda s: live(s, "Screen 2", 1))
step("turn", lambda: rotate("left"), lambda s: live(s, "Screen 2", 1, upright=False))
step("tap turned", tap(1), lambda s: live(s, "Screen 2", 2, upright=False))
step("turn back", lambda: rotate("portrait"), lambda s: live(s, "Screen 2", 2))
step("home and in again", away, lambda s: live(s, "Screen 2", 2))
step("tap after home", tap(2), lambda s: live(s, "Screen 2", 3))
step("back", lambda: drive("tap", 38, 85), lambda s: live(s, "Screen 1", 3) and "Screen 2" not in s)
step("tap after back", tap(3), lambda s: live(s, "Screen 1", 4))
before = step("split", lambda: drive("tap", "--label", "Split"), lambda s: live(s, "Lower", 4))
for name, between in (("two layouts at once", "false"), ("a frame between two layouts", "true")):
    after = step(name, lambda: drive("tap", "--label", "Native button"),
                 lambda s: live(s, "Lower", 4) and said(f"laid out twice, frame between: {between}"))
    if lower_half(before) != lower_half(after):
        failed.append(f"{name}: the picture shows the first")
if pid() != started or started is None:
    failed.append(f"the process changed: {started}, {pid()}")
bad = [line.strip() for line in open(LOG, encoding="utf-8", errors="replace") if re.search("panicked|held up a frame", line)]
print("log:", bad or "no panic, no held up frame")
if held:
    rotate("portrait")
simctl("terminate", UDID, BUNDLE)
print("FAILED: " + ", ".join(failed) if failed or bad else "all steps passed")
sys.exit(bool(failed or bad))
