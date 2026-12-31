"""Verify relay latency with known phone clock and media delay in Chromium.

Run after npm run build in web-src with a Python environment containing Playwright.
"""
import base64
import json
import mimetypes
from pathlib import Path
import re
from urllib.parse import urlparse

from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[2]
IDR = "AAAAAWdCwArZCWwEQAAAAwBAAAAFI8SJkgAAAAFoy4PLIAAAAAFliIQEvEYoAAnhxwABEyjgACevJ114"
ORIGIN = "https://relay.test"
URL = ORIGIN + "/phone-control?room=video#token=" + "a" * 64

FIXTURE = r"""
(() => {
    const net = fetch, phoneOffset = 50_000;
    const settings = window.relayTest = {delay: 60, pause: false, clocks: 0, aborted: 0, hold: false};
    const au = Uint8Array.from(atob("__IDR__"), c => c.charCodeAt(0));
    const ts = time => String(Math.round((time + phoneOffset) * 1000));
    window.fetch = (url, options) => {
        const path = new URL(url, location.href).pathname;
        const signal = options?.signal;
        if (path.endsWith("/screen/video")) {
            let timer;
            return Promise.resolve(new Response(new ReadableStream({
                start(controller) {
                    timer = setInterval(() => {
                        if (settings.pause) return;
                        const meta = new TextEncoder().encode(JSON.stringify({
                            type: "frame", instanceId: "phone", version: 1, generation: "1",
                            screenEpoch: "7", codec: "avc1.42c00a", width: 32, height: 32,
                            keyFrame: true, timestampUs: ts(performance.now() - settings.delay)
                        }));
                        const out = new Uint8Array(8 + meta.length + au.length);
                        const header = new DataView(out.buffer);
                        header.setUint32(0, out.length - 4);
                        header.setUint32(4, meta.length);
                        out.set(meta, 8); out.set(au, 8 + meta.length);
                        controller.enqueue(out);
                    }, 33);
                    signal.addEventListener("abort", () => { clearInterval(timer); controller.close(); }, {once:true});
                },
                cancel() { clearInterval(timer); }
            })));
        }
        if (path.endsWith("/clock")) {
            settings.clocks++;
            return new Promise((resolve, reject) => {
                const timer = settings.hold ? null : setTimeout(() => {
                    const receiveTimeUs = ts(performance.now());
                    setTimeout(() => resolve(Response.json({instanceId:"phone", receiveTimeUs,
                        sendTimeUs:receiveTimeUs})), 10);
                }, 10);
                signal.addEventListener("abort", () => {
                    clearTimeout(timer); settings.aborted++; reject(new DOMException("Aborted", "AbortError"));
                }, {once:true});
            });
        }
        return net(url, options);
    };
})();
"""


def latency_of(page):
    text = page.locator("#liveLatency").text_content()
    parts = re.fullmatch(r"约 (\d+) ms", text)
    assert parts is not None, text
    return int(parts[1])


def wait_latency(page, lower, upper, timeout=6500):
    page.wait_for_function(
        """([lo, hi]) => {
            const estimate = document.querySelector('#liveLatency').textContent.match(/^约 (\\d+) ms$/);
            return estimate && +estimate[1] >= lo && +estimate[1] <= hi;
        }""", arg=[lower, upper], timeout=timeout,
    )
    return latency_of(page)


def start(browser, clock_supported):
    page = browser.new_page(viewport={"width": 450, "height": 800})
    page.add_init_script(FIXTURE.replace("__IDR__", IDR))
    errors, actions = [], []
    page.on("pageerror", lambda error: errors.append(str(error)))
    # Screenshot fixture is a real tiny JPEG from the browser, not media timing data.
    jpeg = base64.b64decode(page.evaluate("document.createElement('canvas').toDataURL('image/jpeg').split(',')[1]"))

    def route_request(route):
        path = urlparse(route.request.url).path
        if path.endswith("/status"):
            status = {"connected": True, "instanceId": "phone", "videoSupported": True,
                      "tapSupported": True, "globalActionsSupported": True, "snapshotSupported": True}
            if clock_supported:
                status["videoClockSupported"] = True
            route.fulfill(json=status)
        elif path.endswith("/screen/latest.jpg"):
            route.fulfill(body=jpeg, content_type="image/jpeg", headers={"X-Frame-Metadata": json.dumps(
                {"instanceId": "phone", "frameId": "1", "screenEpoch": "7"})})
        elif path.endswith("/actions/global"):
            actions.append(route.request.post_data_json)
            route.fulfill(json={"status": "completed"})
        else:
            asset = ROOT / "web" / ("phone-control.html" if path == "/phone-control" else path.lstrip("/"))
            assert asset.is_relative_to(ROOT / "web") and asset.is_file(), path
            route.fulfill(body=asset.read_bytes(), content_type=mimetypes.guess_type(str(asset))[0] or "text/plain")

    page.route(ORIGIN + "/**", route_request)
    page.goto(URL)
    expect(page.locator("#screen")).to_be_visible()
    return page, errors, actions


def video_delay_and_cancellation(browser):
    page, errors, actions = start(browser, clock_supported=True)
    baseline = wait_latency(page, 40, 95)
    page.locator("#connection").click()
    expect(page.locator("#latencyStatus")).to_have_text(re.compile(r"^约 \d+ ms · 校时误差约 ±\d+ ms$"))
    page.locator("#closePanel").click()
    page.evaluate("Object.assign(relayTest, {pause:true, delay:160})")
    expect(page.locator("#liveLatency")).to_have_text("—", timeout=4500)
    page.evaluate("Object.assign(relayTest, {pause:false, hold:true})")
    delayed = wait_latency(page, 140, 195)
    assert 75 <= delayed - baseline <= 125, (baseline, delayed)

    page.wait_for_function("relayTest.clocks >= 2")
    page.locator('.tool-button[data-global-action="HOME"]').click()
    expect(page.locator("#action")).to_have_text("主屏已完成")
    assert len(actions) == 1 and actions[0]["action"] == "HOME"
    # Clearing the one-line receipt must not invalidate an in-progress gesture.
    before = page.locator("#screen").bounding_box()
    expect(page.locator("#action")).to_have_text("", timeout=3500)
    after = page.locator("#screen").bounding_box()
    assert all(abs(after[k] - before[k]) <= 1 for k in ("x", "y", "width", "height"))
    page.locator("#openPanel").click()
    page.locator("#mode").select_option("snapshot")
    page.locator("#closePanel").click()
    expect(page.locator("#screen")).to_be_visible()
    expect(page.locator("#liveLatency")).to_have_text("—")
    page.wait_for_function("relayTest.aborted === 1")
    assert not errors, errors
    page.close()
    return baseline, delayed


def snapshot_refresh_survives_mode_switch(browser):
    page, errors, _ = start(browser, clock_supported=False)
    held = []
    def first_snapshot(route):
        held.append(route)
    page.route("**/screen/latest.jpg", first_snapshot, times=1)
    page.locator("#openPanel").click()
    mode = page.locator("#mode")
    with page.expect_request("**/screen/latest.jpg"):
        mode.select_option("snapshot")
    expect(page.locator("#quickRefresh")).to_be_disabled()
    mode.select_option("video")
    expect(page.locator("#quickRefresh")).to_be_hidden()
    mode.select_option("snapshot")
    expect(page.locator("#screen")).to_be_visible()
    expect(page.locator("#quickRefresh")).to_be_enabled()
    held[0].fulfill(status=503, json={"code":"old_snapshot"})
    page.locator("#closePanel").click()
    with page.expect_response("**/screen/latest.jpg") as request:
        page.locator("#quickRefresh").click()
    assert request.value.status == 200
    expect(page.locator("#screen")).to_be_visible()
    assert not errors, errors
    page.close()


def legacy_video_unmeasured(browser):
    page, errors, _ = start(browser, clock_supported=False)
    expect(page.locator("#liveFrameRate")).to_have_text(re.compile(r"^\d+\.\d FPS$"))
    expect(page.locator("#liveLatency")).to_have_text("—")
    page.locator("#connection").click()
    expect(page.locator("#latencyStatus")).to_have_text("当前设备不支持")
    assert page.evaluate("relayTest.clocks") == 0
    assert not errors, errors
    page.close()


if __name__ == "__main__":
    with sync_playwright() as p:
        browser = p.chromium.launch(
            executable_path="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            headless=True, args=["--no-proxy-server"],
        )
        baseline, delayed = video_delay_and_cancellation(browser)
        legacy_video_unmeasured(browser)
        snapshot_refresh_survives_mode_switch(browser)
        browser.close()
    print(f"PASS video_delay_and_cancellation: {baseline} -> {delayed} ms, no probe blocks controls")
    print("PASS legacy_video_unmeasured")
    print("PASS snapshot_refresh_survives_mode_switch")
