"""Reproduce the fixed-source tests using an ephemeral loopback Hub and the production publisher.

See README.md for input files. Does not require a device, existing room, secret or private CA.
"""

import argparse
import base64
import fcntl
import hashlib
import json
import math
import os
import re
import secrets
import ssl
import struct
import subprocess
import tempfile
import threading
import time
from pathlib import Path
from urllib.parse import urlencode, urlsplit
from urllib.request import HTTPSHandler, ProxyHandler, Request, build_opener

import cdn_profiles as profiles
import last_hop as lh
import run as bench
from playwright.sync_api import expect, sync_playwright

hub = Path(__file__).resolve().parents[3]


def until(fn, secs):
    end = time.monotonic() + secs
    while time.monotonic() < end:
        if v := fn():
            return v
        time.sleep(0.05)
    raise TimeoutError("fixture rendezvous")


def evaluate_js():
    s = (hub / "web-src/static/phone-evaluation.js").read_text()
    old = 'await Promise.race([read.then(()=>{throw Error("媒体连接提前结束");}),sleep((cfg.warmupS+cfg.durationS)*1000,signal)]);'
    assert s.count(old) == 1
    s = s.replace(
        "if(measured())m.received++;",
        "if(window.fixedEpochUs===undefined || timestamp<window.fixedEpochUs)return; if(measured())m.received++;",
    )
    s = s.replace(
        old,
        """const coord=await api("/evaluation/"+ticket.runId+"/go",{method:"POST",body:JSON.stringify({originMs:performance.timeOrigin,offset:result.clockBefore?.offset})},deadline(17000,signal)); window.fixedEpochUs=coord.baseUs;
       m.start=coord.baseUs/1000+result.clockBefore.offset; window.cdnStart=m.start;
       await Promise.race([read.then(()=>{throw Error("媒体连接提前结束");}),sleep(Math.max(0,m.start+(cfg.warmupS+cfg.durationS)*1000+650-now()),signal)]);""",
    )
    # Increase chance of valid calibration without selecting results by playback quality.
    s = s.replace("AbortSignal.timeout(3500),1", "AbortSignal.timeout(5000),2")
    return s


INIT = """const cd=VideoDecoder.prototype.decode; window.encHashes=[];window.encPending=[];window.decodeCalls=[];
VideoDecoder.prototype.decode=function(chunk){const b=new Uint8Array(chunk.byteLength);chunk.copyTo(b);const pts=chunk.timestamp;
window.decodeCalls.push([pts,performance.now()]);
window.encPending.push(crypto.subtle.digest('SHA-256',b).then(x=>window.encHashes.push([pts,Array.from(new Uint8Array(x),a=>a.toString(16).padStart(2,'0')).join('')])));return cd.call(this,chunk)};"""


def latency_metrics(rows, warm, duration, decode_calls=()):
    """Source epoch -> Canvas, plus time-weighted age of the held picture.

    rows: [draw offset in ms, source frame index at 30 Hz, latency in ms].
    Unlike drawn-frame quantiles, freshness includes freezes and no-picture time.
    Input preparation/hash checks are not included in this calculation.
    """
    begin, end = warm * 1000, (warm + duration) * 1000
    sampled = [r for r in rows if warm * 30 <= r[1] < (warm + duration) * 30]
    def quantile(values, q):
        values = sorted(values)
        return round(values[math.ceil(q * len(values)) - 1], 2) if values else None

    intervals, previous, cursor = [], None, begin
    for at, index, latency in rows:
        if at < begin:
            previous = at - latency
            continue
        stop = min(at, end)
        if stop > cursor and previous is not None:
            intervals.append((cursor - previous, stop - previous))
        cursor = max(cursor, stop)
        if at >= end:
            break
        previous = at - latency
    if cursor < end and previous is not None:
        intervals.append((cursor - previous, end - previous))
    total = duration * 1000
    known = sum(b - a for a, b in intervals)
    def below(limit):
        return sum(max(0, min(b, limit) - a) for a, b in intervals)
    def age_percentile(q):
        if not intervals or known < total * q:
            return None  # More than (1-q) of the window had no picture.
        lo, hi = 0, max(b for a, b in intervals)
        for _ in range(50):
            mid = (lo + hi) / 2
            if below(mid) < q * total:
                lo = mid
            else:
                hi = mid
        return round(hi, 2)
    decode = dict(decode_calls)
    decode_to_draw = [at - decode[index] for at, index, latency in sampled if index in decode]
    return {
        "latencyP50Ms": quantile([r[2] for r in sampled], .50),
        "latencyP95Ms": quantile([r[2] for r in sampled], .95),
        "latencyP99Ms": quantile([r[2] for r in sampled], .99),
        "decodeToDrawP50Ms": quantile(decode_to_draw, .50),
        "decodeToDrawP95Ms": quantile(decode_to_draw, .95),
        "freshTimePercent": round(100 * below(200) / total, 2),
        "noPicturePercent": round(100 * (total - known) / total, 2),
        "pictureAgeP50Ms": age_percentile(.50),
        "pictureAgeP95Ms": age_percentile(.95),
        "deadlineDeliveryPercent": {
            str(ms): round(100 * sum(r[2] <= ms for r in sampled) / (duration * 30), 2)
            for ms in (100, 200, 400)
        },
    }


def trial(dest, case, seed, proto, chrome, work, cfg, mf, units, upstream, receiver_bundle=None):
    warm, duration = (2, 10) if case != "long_step" else (2, 98)
    n = (warm + duration) * 30
    nonce = secrets.token_hex(8)
    origin = cfg["origin"]
    host = urlsplit(origin).hostname
    assert host == "127.0.0.1"
    base = origin + "/api/v1/remote-control/rooms/" + cfg["room"]

    def private_read(k):
        try:
            return json.loads((work / k).read_text())
        except (FileNotFoundError, ValueError):
            return {}

    def clear():
        for k in ("go", "base", "end"):
            (work / k).unlink(missing_ok=True)

    def trigger(nonce, n):
        (work / "go.tmp").write_text(json.dumps(dict(run=nonce, count=n)))
        (work / "go.tmp").replace(work / "go")
        return until(
            lambda: v if (v := private_read("base")).get("run") == nonce else None, 4
        )

    clear()
    until(lambda: not private_read("ready"), 12)
    cert = work / "cert.pem"
    opener = build_opener(
        ProxyHandler({}),
        HTTPSHandler(context=ssl.create_default_context(cafile=str(cert))),
    )

    def ticket():
        req = Request(
            base + "/media/ticket",
            method="POST",
            headers={"Authorization": "Bearer " + cfg["token"]},
        )
        with opener.open(req, timeout=8) as res:
            return json.load(res)

    ticket0 = ticket()
    issued = time.monotonic()
    port = ticket0["port"]
    flow = lh.Flow(host, port)
    counts = []
    baseinfo = {}
    us = []
    profile = bench.profile("clean", seed, proto, duration, warm)
    pub = subprocess.check_output(
        ["openssl", "x509", "-in", str(cert), "-pubkey", "-noout"]
    )
    der = subprocess.check_output(
        ["openssl", "pkey", "-pubin", "-outform", "DER"], input=pub
    )
    flags = [
        "--no-proxy-server",
        "--disable-background-timer-throttling",
        "--ignore-certificate-errors-spki-list="
        + base64.b64encode(hashlib.sha256(der).digest()).decode(),
    ]
    der = subprocess.check_output(
        ["openssl", "x509", "-in", str(cert), "-outform", "DER"]
    )
    pin = base64.b64encode(hashlib.sha256(der).digest()).decode()
    try:
        with (
            sync_playwright() as pw,
            pw.chromium.launch(
                executable_path=chrome, headless=True, args=flags
            ) as browser,
        ):
            page = browser.new_page()
            page.add_init_script(bench.INIT)
            page.add_init_script(INIT)
            page_errors = []
            fallback = []
            page.on("pageerror", lambda err: page_errors.append(str(err)[:100]))
            page.on(
                "request",
                lambda q: (
                    fallback.append(1)
                    if urlsplit(q.url).path.endswith("/screen/video")
                    else None
                ),
            )
            page.add_init_script(
                'const WT=WebTransport;window.WebTransport=class extends WT{constructor(url,opts){super(url,{...opts,serverCertificateHashes:[{algorithm:"sha-256",value:Uint8Array.from(atob("'
                + pin
                + '"),c=>c.charCodeAt(0))}]})}}'
            )
            page.route(
                origin + "/phone-stream.js",
                lambda route: route.fulfill(
                    body=(hub / "web-src/static/phone-stream.js").read_bytes(),
                    content_type="application/javascript",
                ),
            )
            page.route(
                origin + "/phone-evaluation.js",
                lambda route: route.fulfill(
                    body=evaluate_js(), content_type="application/javascript"
                ),
            )
            if receiver_bundle:
                page.route(origin + "/generated/relay-moq.js", lambda route: route.fulfill(
                    body=receiver_bundle.read_bytes(), content_type="application/javascript"))

            def serve_control(route):
                q = route.request
                if q.method == "DELETE":
                    counts.extend(flow.finish())
                    v = {"phase": "stopped"}
                    us.extend(upstream.finish())
                elif q.method == "GET":
                    v = {"port": port, "deviceReady": True, "repairConfigurable": False}
                elif q.url.endswith("/evaluation"):
                    v = {
                        **(ticket0 if time.monotonic() - issued < 6 else ticket()),
                        "runId": "fixed",
                        "upstreamRepairMode": "firmwareDefault",
                    }
                    v["port"] = flow.port
                elif q.url.endswith("/go"):
                    until(lambda: private_read("ready").get("ready"), 9)
                    incoming = q.post_data_json
                    assert isinstance(incoming.get("offset"), (int, float))
                    t = trigger(nonce, n)
                    baseinfo.update(t)
                    base_wall = (
                        incoming["originMs"] + incoming["offset"] + t["baseUs"] / 1000
                    ) / 1000
                    zero = time.monotonic() + base_wall - time.time()
                    if zero < time.monotonic() + 0.1:
                        raise ValueError("origin arm too late")
                    pair = (
                        profiles.LONG_STEP
                        if case == "long_step"
                        else profiles.CASES[
                            {"up_iid1": "clean", "both_iid1": "iid1"}.get(case, case)
                        ]
                    )

                    def arm_upstream():
                        ack, media = profiles.CASES[
                            "iid1" if case in ("up_iid1", "both_iid1") else "clean"
                        ]
                        with upstream.l:
                            upstream.pipes = [
                                profiles.ProfilePipe(c, seed + 10531 + i * 7919, zero)
                                for i, c in enumerate((media, ack))
                            ]

                    timer = threading.Timer(
                        max(0, zero - time.monotonic()), arm_upstream
                    )
                    timer.daemon = True
                    timer.start()
                    with flow.l:
                        flow.pipes = [
                            profiles.ProfilePipe(c, seed + 7919 * i, zero)
                            for i, c in enumerate(pair)
                        ]
                    v = t
                else:
                    v = {}
                route.fulfill(json=v)

            page.route(base + "/evaluation**", serve_control)
            page.goto(
                origin
                + "/phone-evaluation?"
                + urlencode({"room": cfg["room"]})
                + "#"
                + urlencode({"token": cfg["token"]}),
                wait_until="domcontentloaded",
                timeout=15000,
            )
            expect(page.locator("#status")).to_contain_text("手机已就绪", timeout=10000)
            page.locator("#load").set_input_files(
                {
                    "name": "p.json",
                    "mimeType": "application/json",
                    "buffer": json.dumps(
                        {"schemaVersion": 1, "runs": [{"profile": profile}]}
                    ).encode(),
                }
            )
            expect(page.locator("#message")).to_contain_text("已载入")
            page.locator("#start").click()
            expect(page.locator("#history tr")).to_have_count(
                1, timeout=(duration + warm + 45) * 1000
            )
            o = json.loads(page.locator("#details").text_content())
            m = o.get("metrics") or {}
            if (
                o.get("outcome") not in ("完成", "无画面")
                or m.get("sampleMs") != duration * 1000
                or len(counts) != 2
                or fallback
                or o.get("track", {}).get("transport") != proto
            ):
                why = str(o.get("reason", "n/a")).replace(host, "[host]")
                raise ValueError(
                    "incomplete: " + re.sub(r"[0-9a-f]{32,}", "[id]", why)[:120]
                )
            receipt = private_read("end")
            assert (
                receipt.get("run") == nonce
                and receipt["accepted"] == receipt["frames"] == n
            )
            assert (
                receipt["sha256"]
                == hashlib.sha256(
                    b"".join(units[i % len(units)] for i in range(n))
                ).hexdigest()
            )
            if receipt["maxLateUs"] > 50000:
                raise ValueError(
                    "source schedule missed 50ms budget: " + str(receipt["maxLateUs"])
                )
            hashes = page.evaluate(
                "async()=>{await Promise.all(window.encPending);return window.encHashes}"
            )
            t0 = baseinfo["baseUs"]
            trace = page.evaluate("window.benchDraws")
            off = o["clockBefore"]["offset"]
            checked = set()

            def idx(t):
                i = round((t - t0) * 30 / 1e6)
                assert 0 <= i < n and abs(t - (t0 + i * 1_000_000 // 30)) < 2
                return i

            for t, v in hashes:
                i = idx(t)
                assert v == mf["frames"][i % len(units)]["sha256"]
                checked.add(i)
            assert all(idx(t) in checked for _, t in trace)
            rows = [
                [at - (t0 / 1000 + off), idx(t), at - t / 1000 - off] for at, t in trace
            ]
            assert all(a[1] < b[1] for a, b in zip(rows, rows[1:]))
            eligible = [v for v in rows if v[1] >= warm * 30]
            errs = [
                (o.get(k) or {}).get("error") for k in ["clockBefore", "clockAfter"]
            ]
            clock = o["clockStatus"] == "verified" and all(
                v is not None and v <= 25 for v in errs
            )
            v = dict(
                case=case,
                seed=seed,
                protocol=proto,
                fps=m["drawnFps"],
                stalls=m["stalls"],
                stallMs=m["stallMs"],
                maxGapMs=m["longestGapMs"],
                threshold=m["stallThresholdMs"],
                duration=duration,
                warm=warm,
                timely=round(
                    100
                    * sum(-errs[0] - 1 <= z[2] <= 200 for z in eligible)
                    / (duration * 30),
                    2,
                )
                if clock
                else None,
                p95=round(
                    sorted(z[2] for z in eligible)[math.ceil(0.95 * len(eligible)) - 1],
                    1,
                )
                if clock and eligible
                else None,
                drawn=m["drawnFrames"],
                uniqueDecoded=len(checked),
                sampledDecoded=sum(i >= warm * 30 for i in checked),
                sourceFrames=n,
                accepted=receipt["accepted"],
                sourceHash=receipt["sha256"],
                maxOriginLateMs=round(receipt["maxLateUs"] / 1000, 2),
                clock=clock,
                clockErrorsMs=errs,
                clockStatus=o["clockStatus"],
                discontinuities=m["discontinuities"],
                keyRequests=m["keyRequests"],
                queueDrops=m["decoderQueueDrops"],
                counts=counts,
                browser=browser.version,
                httpsFallback=False,
                relativeDraws=rows,
                drawOffsetsMs=m["drawOffsetsMs"],
            )
            assert v["threshold"] == 200
            v["topology"] = "isolated localhost"
            v["upperCounts"] = us
            v["shaperVersion"] = 3
            v["proxyBypass"] = False
            calls = page.evaluate("window.decodeCalls")
            calls = [(idx(t), at - (t0 / 1000 + off)) for t, at in calls]
            v["latencyMetrics"] = latency_metrics(rows, warm, duration, calls) if clock else None
            v["receiverSha256"] = hashlib.sha256(
                (receiver_bundle or hub / "web/generated/relay-moq.js").read_bytes()).hexdigest()
            v["measurementBoundary"] = "scheduled encoded AU publication to Canvas draw (encoding excluded)"
            v["relayPolicy"] = os.environ.get("CDN_FIXED_POLICY", "baseline")
            if v["relayPolicy"] == "xor12":
                v["xorStats"] = page.evaluate("window.cdnXorStats || null")
            if receiver_bundle:
                v["receiverErasureControl"] = page.evaluate("window.xorInjectedErasures || 0")
            v["relayAgeMs"] = int(os.environ.get("CDN_FIXED_AGE_MS", "200"))
            v["fixtureBinaries"] = cfg["fixtureBinaries"]
            dest.write_text(json.dumps(v, ensure_ascii=False))
            print(
                "OK",
                case,
                seed,
                proto,
                "fps",
                v["fps"],
                "timely",
                v["timely"],
                "stall",
                v["stallMs"],
                "p95",
                v["p95"],
                flush=True,
            )
    except Exception as error:
        error.benchmark_phase = "playback" if baseinfo else "setup"
        raise
    finally:
        flow.close()
        clear()


def run(args):
    os.umask(0o077)
    mf = json.loads((args.clip_dir / "source-manifest.json").read_text())
    raw = (args.clip_dir / "fixed-2m.h264").read_bytes()
    assert (mf["codec"], mf["width"], mf["height"], mf["fps"], mf["units"]) == (
        "avc1.42c01f",
        720,
        1280,
        30,
        300,
    )
    assert hashlib.sha256(raw).hexdigest() == mf["sha256"]
    pos = 0
    units = []
    clip = bytearray(struct.pack(">I", len(mf["frames"])))
    for frame in mf["frames"]:
        data = raw[pos : pos + frame["size"]]
        pos += len(data)
        assert hashlib.sha256(data).hexdigest() == frame["sha256"]
        units.append(data)
        clip.extend(struct.pack(">BI", frame["key"], len(data)) + data)
    assert pos == len(raw)
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=True)
    native = args.agent_root.resolve() / "moq/native"
    if args.publisher_bin:
        publisher = args.publisher_bin.resolve(strict=True)
    else:
        subprocess.run(
            ["cargo", "+1.95.0", "build", "--locked", "--example", "cdn_replay"],
            cwd=native,
            check=True,
        )
        target = Path(os.environ.get("CARGO_TARGET_DIR", str(native / "target")))
        publisher = (target / "debug/examples/cdn_replay").resolve(strict=True)
    if args.hub_test_bin:
        args.hub_test_bin = args.hub_test_bin.resolve(strict=True)
    assert publisher.is_file() and os.access(publisher, os.X_OK)
    assert not args.hub_test_bin or (args.hub_test_bin.is_file() and os.access(args.hub_test_bin, os.X_OK))
    with tempfile.TemporaryDirectory(prefix="fixed-cdn-") as tmp:
        w = Path(tmp)
        (w / "clip.bin").write_bytes(clip)
        services = []
        up = None

        def spawn(cmd, cwd, env, key):
            with (out / key).open("w") as f:
                services.append(
                    subprocess.Popen(
                        cmd, cwd=cwd, env=env, stdout=f, stderr=subprocess.STDOUT
                    )
                )

        try:
            spawn(
                ([str(args.hub_test_bin), "fixed_cdn_reference_server", "--ignored", "--nocapture"]
                 if args.hub_test_bin else [
                    "cargo",
                    "+1.95.0",
                    "test",
                    "--locked",
                    "--features",
                    "remote-control",
                    "fixed_cdn_reference_server",
                    "--",
                    "--ignored",
                    "--nocapture",
                ]),
                hub,
                dict(os.environ, CDN_REPLAY_DIR=tmp),
                "hub.log",
            )
            until(lambda: (w / "access.private.json").exists(), 240)
            cfg = json.loads((w / "access.private.json").read_text())
            cfg["fixtureBinaries"] = {
                "publisherSha256": hashlib.sha256(publisher.read_bytes()).hexdigest(),
                "hubTestSha256": (hashlib.sha256(args.hub_test_bin.read_bytes()).hexdigest()
                                  if args.hub_test_bin else None),
            }
            up = lh.Flow("127.0.0.1", cfg["devicePort"])
            (w / "publisher.private.json").write_text(
                json.dumps({**cfg, "devicePort": up.port})
            )
            spawn(
                [str(publisher), tmp],
                native,
                dict(os.environ),
                "origin.log",
            )
            status = Request(
                cfg["origin"] + "/api/v1/remote-control/rooms/cdn/status",
                headers={"Authorization": "Bearer " + cfg["token"]},
            )
            opener = build_opener(ProxyHandler({}), HTTPSHandler(
                context=ssl.create_default_context(cafile=str(w / "cert.pem"))))
            def online():
                with opener.open(status, timeout=4) as response:
                    return json.load(response).get("connected")
            until(online, 20)
            arms = args.protocols + (["candidate"] if args.candidate_bundle else [])
            for case, seed, arm in bench.schedule(
                args.cases, args.seeds, arms
            ):
                proto = "datagram" if arm == "candidate" else arm
                bundle = args.candidate_bundle if arm == "candidate" else args.receiver_bundle
                dest = out / f"{case}-{seed}-{arm}.json"
                if dest.exists():
                    raise FileExistsError("use a new output directory")
                try:
                    trial(dest, case, seed, proto, args.chrome, w, cfg, mf, units, up, bundle)
                except Exception as error:
                    if not args.continue_on_error:
                        raise
                    # Preserve unsuccessful runs separately from completed-run
                    # quantiles. A media disconnect is a failure, not invalid data.
                    reason = re.sub(r"[0-9a-f]{32,}", "[id]", str(error))[:500]
                    phase = "source" if reason.startswith("source schedule missed") else getattr(error, "benchmark_phase", "setup")
                    with (out / "excluded.jsonl").open("a") as f:
                        f.write(json.dumps(dict(case=case, seed=seed, arm=arm,
                            phase=phase, error=type(error).__name__, reason=reason)) + "\n")
                    print("EXCLUDED", case, seed, arm, type(error).__name__, flush=True)
        finally:
            (w / "stop").touch()
            for proc in services:
                try:
                    proc.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    proc.terminate()
                    proc.wait(timeout=5)
            if up:
                up.close()


if __name__ == "__main__":
    a = argparse.ArgumentParser(description=__doc__)
    a.add_argument("--agent-root", required=True, type=Path)
    a.add_argument("--clip-dir", required=True, type=Path)
    a.add_argument("--output", required=True, type=Path)
    a.add_argument(
        "--cases",
        nargs="+",
        choices=[*profiles.CASES, "up_iid1", "both_iid1", "long_step"],
        default=["clean", "iid1", "short_queue"],
    )
    a.add_argument("--seeds", nargs="+", type=int, default=[73, 109, 137])
    a.add_argument("--protocols", nargs="+", choices=["stream", "datagram"], default=["stream", "datagram"])
    a.add_argument("--receiver-bundle", type=Path, help="Test-only receiver build; production assets are unchanged.")
    a.add_argument("--candidate-bundle", type=Path, help="Add a third Datagram arm, rotating run order.")
    a.add_argument("--continue-on-error", action="store_true",
                   help="Record unsuccessful trials and their phase in excluded.jsonl; playback failures must be reported.")
    a.add_argument("--publisher-bin", type=Path, help="Reuse an explicitly built cdn_replay; skips Cargo build.")
    a.add_argument("--hub-test-bin", type=Path, help="Reuse an explicitly built camera-hub test harness; skips Cargo test startup.")
    a.add_argument(
        "--chrome",
        default="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    )
    args = a.parse_args()
    # Separate test rooms isolate network state, not the local capture clock or
    # Chrome decoder scheduler. Serialize live trials for this user on this host.
    lock = Path(tempfile.gettempdir()) / f"camera-hub-cdn-measure-{os.getuid()}.lock"
    fd = os.open(lock, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        run(args)
    finally:
        os.close(fd)
