"""Measure one authorized viewer through a loopback UDP shaper; never manage or alter a Hub room.

Use with the ordinary room's HTTPS origin, room and controller token in a private JSON.
The upstream phone-to-Hub path is real and unshaped. The evaluation page supplies
the same strict decoder and scoring as the dedicated-room benchmark. Only its
reservation/start/finish calls are handled locally; tickets, media, time probes
and key-frame requests go to the real Hub.
"""

import argparse
import heapq
import json
import os
import random
import re
import selectors
import socket
import threading
import time
from pathlib import Path
from urllib.parse import urlencode, urlsplit
from urllib.request import ProxyHandler, Request, build_opener

import run as bench
from playwright.sync_api import Error as BrowserError
from playwright.sync_api import expect, sync_playwright


class Pipe:
    def __init__(self, c, seed):
        self.delay, self.jitter, self.loss, self.rate, self.size = c
        self.rng = random.Random(seed)
        self.q = []
        self.bytes = 0
        self.free = 0
        self.i = 0
        self.stats = {
            k: 0
            for k in (
                "received",
                "receivedBytes",
                "randomDrop",
                "queueDrop",
                "forwarded",
                "forwardedBytes",
            )
        }

    def push(self, t, p):
        s = self.stats
        s["received"] += 1
        s["receivedBytes"] += len(p)
        if self.rng.randrange(10000) < self.loss:
            s["randomDrop"] += 1
            return
        if self.bytes + len(p) > 1024 * self.size or len(self.q) >= 512:
            s["queueDrop"] += 1
            return
        self.free = max(t, self.free) + (
            len(p) * 8 / (1000 * self.rate) if self.rate else 0
        )
        self.i += 1
        due = (
            self.free
            + max(0, self.delay + self.rng.uniform(-self.jitter, self.jitter)) / 1000
        )
        heapq.heappush(self.q, (due, self.i, p))
        self.bytes += len(p)


class Flow:
    def __init__(self, host, port):
        self.timers = []
        self.front = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.front.bind(("127.0.0.1", 0))
        self.port = self.front.getsockname()[1]
        family, _, _, _, target = socket.getaddrinfo(
            host, port, type=socket.SOCK_DGRAM
        )[0]
        self.back = socket.socket(family, socket.SOCK_DGRAM)
        self.back.connect(target)
        self.sender = None
        self.pipes = None
        self.seen = [0, 0]
        self.l = threading.Lock()
        self.stop = False
        self.thread = threading.Thread(target=self.loop, daemon=True)
        self.thread.start()

    def send(self, i, p):
        if not i:
            self.back.send(p)
        elif self.sender:
            self.front.sendto(p, self.sender)

    def loop(self):
        with selectors.DefaultSelector() as sel:
            for i, s in enumerate([self.front, self.back]):
                sel.register(s, selectors.EVENT_READ, i)
            while not self.stop:
                wait = 0.008
                with self.l:
                    for i, q in enumerate(self.pipes or []):
                        t = time.monotonic()
                        while q.q and q.q[0][0] <= t:
                            _, _, p = heapq.heappop(q.q)
                            q.bytes -= len(p)
                            self.send(i, p)
                            q.stats["forwarded"] += 1
                            q.stats["forwardedBytes"] += len(p)
                        if q.q:
                            wait = min(wait, max(0, q.q[0][0] - t))
                for k, _ in sel.select(wait):
                    try:
                        p, a = k.fileobj.recvfrom(65535)
                    except OSError:
                        continue
                    i = k.data
                    if not i:
                        if self.sender is not None and self.sender != a:
                            continue
                        self.sender = a
                    with self.l:
                        self.seen[i] += 1
                        if self.pipes:
                            self.pipes[i].push(time.monotonic(), p)
                        else:
                            self.send(i, p)

    def start(self, case, seed):
        with self.l:
            self.started = time.time()
            self.pipes = [
                Pipe(c, seed + i)
                for i, c in enumerate(
                    bench.CASES["clean" if case == "swing" else case][2:]
                )
            ]
        if case == "swing":

            def change(name):
                with self.l:
                    if self.pipes:
                        for q, c in zip(self.pipes, bench.CASES[name][2:]):
                            q.delay, q.jitter, q.loss, q.rate, q.size = c

            for sec, name in ((8, "down_cell"), (23, "clean")):
                timer = threading.Timer(sec, change, args=[name])
                timer.daemon = True
                self.timers.append(timer)
                timer.start()

    def finish(self):
        with self.l:
            s = [q.stats.copy() for q in self.pipes] if self.pipes else []
            self.pipes = None
            return s

    def close(self):
        for timer in self.timers:
            timer.cancel()
        self.stop = True
        self.thread.join(1)
        self.front.close()
        self.back.close()


def trial(args, cfg, case, seed, protocol):
    name = f"{case}-{seed}-{protocol}.json"
    path = args.output / name
    if path.exists():
        raise FileExistsError("Use a new output directory for each benchmark.")
    origin = cfg["origin"].rstrip("/")
    host = urlsplit(origin).hostname
    if (
        urlsplit(origin).scheme != "https"
        or not host
        or not re.fullmatch(r"[A-Za-z0-9.-]+", host)
        or not re.fullmatch(r"[\w-]{1,64}", cfg["room"])
        or not re.fullmatch(r"[0-9a-fA-F]{64}", cfg["token"])
    ):
        raise ValueError("Expected a room HTTPS origin, room ID, and controller token.")
    base = origin + "/api/v1/remote-control/rooms/" + cfg["room"]
    opener = build_opener(ProxyHandler({}))

    def ticket():
        req = Request(
            base + "/media/ticket",
            method="POST",
            headers={"Authorization": "Bearer " + cfg["token"]},
        )
        with opener.open(req, timeout=10) as response:
            return json.load(response)

    first = ticket()
    issued = time.monotonic()
    if (
        first["path"] != "/api/v1/remote-control/media/moq"
        or not 0 < first["port"] <= 65535
    ):
        raise ValueError("Unexpected media endpoint")
    flow = Flow(host, first["port"])
    profile = bench.profile(
        "down_cell" if case == "swing" else case,
        seed,
        protocol,
        args.duration,
        args.warmup,
    )
    counts, fallbacks = [], []
    try:
        mapping = f"MAP {host}:{first['port']} 127.0.0.1:{flow.port}"
        with (
            sync_playwright() as pw,
            pw.chromium.launch(
                executable_path=args.chrome,
                headless=True,
                args=[
                    "--no-proxy-server",
                    "--disable-background-timer-throttling",
                    "--host-resolver-rules=" + mapping,
                ],
            ) as browser,
        ):
            page = browser.new_page()
            page.add_init_script(bench.INIT)
            page.on(
                "request",
                lambda r: (
                    fallbacks.append(True)
                    if urlsplit(r.url).path.endswith("/screen/video")
                    else None
                ),
            )

            def control(route):
                req = route.request
                if req.method == "DELETE":
                    counts.extend(flow.finish())
                    reply = {"phase": "stopped"}
                elif req.method == "GET":
                    reply = {
                        "port": flow.port,
                        "deviceReady": True,
                        "repairConfigurable": False,
                    }
                elif req.url.endswith("/evaluation"):
                    fresh = first if time.monotonic() - issued < 6 else ticket()
                    assert fresh["port"] == first["port"]
                    reply = {
                        **fresh,
                        "runId": "local-viewer",
                        "upstreamRepairMode": "firmwareDefault",
                    }
                else:
                    flow.start(case, seed)
                    reply = {}
                route.fulfill(json=reply)

            page.route(base + "/evaluation**", control)
            page.goto(
                origin
                + "/phone-evaluation?"
                + urlencode({"room": cfg["room"]})
                + "#"
                + urlencode({"token": cfg["token"]}),
                wait_until="domcontentloaded",
            )
            expect(page.locator("#status")).to_contain_text("手机已就绪")
            profile_file = {"schemaVersion": 1, "runs": [{"profile": profile}]}
            page.locator("#load").set_input_files(
                {
                    "name": "profile.json",
                    "mimeType": "application/json",
                    "buffer": json.dumps(profile_file).encode(),
                }
            )
            expect(page.locator("#message")).to_contain_text("已载入")
            page.locator("#start").click()
            expect(page.locator("#history tr")).to_have_count(
                1, timeout=(args.duration + args.warmup + 35) * 1000
            )
            value = json.loads(page.locator("#details").text_content())
            m = value.get("metrics") or {}
            if (
                value.get("outcome") not in ("完成", "无画面")
                or m.get("sampleMs") != args.duration * 1000
                or (value.get("track") or {}).get("transport") != protocol
                or fallbacks
                or len(counts) != 2
                or not all(v["received"] for v in counts)
            ):
                raise ValueError("No complete sample on the selected shaped path")
            summary = {
                "case": case,
                "seed": seed,
                "protocol": protocol,
                "profile": profile,
                "format": value.get("format"),
                "metrics": m,
                "browser": browser.version,
                "clock": value["clockStatus"],
                "clockErrorMs": [
                    (value.get(k) or {}).get("error")
                    for k in ("clockBefore", "clockAfter")
                ],
                "directions": ["viewer_to_hub", "hub_to_viewer"],
                "udp": counts,
                "httpsVideoFallback": False,
            }
            trace = page.evaluate("window.benchDraws")
            summary["playout"] = bench.trace_metrics(value, trace)
            path.write_text(json.dumps(summary, ensure_ascii=False))
            print(name, m["drawnFps"], m["timelyPercent"], m["stallMs"], flush=True)
    finally:
        flow.close()


if __name__ == "__main__":
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--access", type=Path, required=True)
    ap.add_argument("--output", type=Path, required=True)
    ap.add_argument(
        "--cases",
        nargs="+",
        choices=["clean", "down_cell", "queue", "swing"],
        default=["clean", "down_cell", "queue"],
    )
    ap.add_argument("--seeds", nargs="+", type=int, default=[73, 109, 137])
    ap.add_argument(
        "--protocols",
        nargs="+",
        choices=["stream", "datagram"],
        default=["stream", "datagram"],
    )
    ap.add_argument("--warmup", type=int, default=3)
    ap.add_argument("--duration", type=int, default=15)
    ap.add_argument(
        "--chrome",
        default="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    )
    args = ap.parse_args()
    if (
        not 0 <= args.warmup <= 30
        or not 3 <= args.duration <= 180
        or ("swing" in args.cases and (args.warmup != 3 or args.duration != 37))
    ):
        ap.error(
            "Use 3 s warm-up and 37 s sample for swing; other cases support 0–30 / 3–180 s."
        )
    os.umask(0o077)
    args.output.mkdir(parents=True, exist_ok=True)
    cfg = json.loads(args.access.read_text())
    for case, seed, proto in bench.schedule(args.cases, args.seeds, args.protocols):
        try:
            trial(args, cfg, case, seed, proto)
        except (BrowserError, OSError, AssertionError, ValueError, KeyError) as e:
            # Browser exceptions can contain the URL fragment. Do not print it.
            raise SystemExit(
                f"Failed {case}/{seed}/{proto}: {type(e).__name__}"
            ) from None
