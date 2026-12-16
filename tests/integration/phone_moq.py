"""Browser integration for relay transport selection, fallback, and independent audio."""
import json
import mimetypes
from urllib.parse import urlparse

from playwright.sync_api import expect, sync_playwright
from phone_latency import FIXTURE, IDR, ORIGIN, ROOT, URL

OPUS = "fIf8tLVje4P1sAApqjAi3UJ2LY/myfY1BvC6MSf4F4wf/JBPv4Bwp0cJY0npPpExO5eoKZHO1hDdlO3CovCOJsGZiKsRnkznjtN4k9DzRnK0Zg7Q"
STUB = r"""
const pause = (ms) => new Promise(resolve => setTimeout(resolve, ms));
const bytes = (sample) => Uint8Array.from(atob(sample), c => c.charCodeAt(0));
const sample = {video: bytes("__IDR__"), audio: bytes("__OPUS__")};
function packet(kind) {
    const meta = new TextEncoder().encode(JSON.stringify({
        ...(kind === "video" ? {type:"frame", codec:"avc1.42c00a", width:32, height:32,
            screenEpoch:"7", keyFrame:true} : {type:"audio", codec:"opus", sampleRate:48000, channels:2}),
        version:1, instanceId:"phone", generation:"1", timestampUs:String(Math.round(performance.now()*1000)),
    }));
    const out = new Uint8Array(4 + meta.length + sample[kind].length);
    new DataView(out.buffer).setUint32(0, meta.length);
    out.set(meta, 4); out.set(sample[kind], 4+meta.length);
    return out;
}
export async function open({signal, url, namespace, catalogTrack, ticket}) {
    if (url.origin !== "https://relay.test:4443" || namespace !== "room-media" || catalogTrack !== "catalog" || url.search || ticket.length !== 64) {
        throw new Error("incorrect connection inputs");
    }
    const state = window.viewerTest;
    state.opens++;
    signal.addEventListener("abort", () => state.closes++, {once:true});
    if (state.blockUdp) {
        await new Promise((_, reject) => signal.addEventListener("abort", () => reject(signal.reason), {once:true}));
    }
    const entries = Object.keys(sample).map(kind => ({name: "fixture-" + kind, kind, sourceId: kind, primary:true}));
    return {
        closed: signal,
        observe(callback) { callback({tracks: entries}); },
        async read(kind, request, accept, gap, {selection, onTrack}) {
            const track = {...entries.find(track => track.kind === kind),
                transport: state.datagrams ? selection.preference() : "stream"};
            onTrack(track);
            state.reads.push(kind);
            try {
                while (!signal.aborted && !request.aborted) {
                    if (kind !== "video" || !state.pauseVideo) await accept(packet(kind), track);
                    await pause(33);
                }
            } finally { state.stops.push(kind); }
        }
    };
}
"""


def start(browser, blocked, datagrams=False):
    page = browser.new_page(viewport={"width": 450, "height": 800})
    page.add_init_script(FIXTURE.replace("__IDR__", IDR))
    page.add_init_script("window.viewerTest = " + json.dumps(
        {"opens": 0, "closes": 0, "reads": [], "stops": [], "blockUdp": blocked,
         "pauseVideo": False, "datagrams": datagrams}))
    errors, tickets, actions = [], [], []
    page.on("pageerror", lambda error: errors.append(str(error)))

    def route_request(route):
        path = urlparse(route.request.url).path
        if path.endswith("/status"):
            route.fulfill(json={"connected": True, "instanceId": "phone", "videoSupported": True,
                               "audioSupported": True, "mediaMoqSupported": True, "mediaDatagramSupported":datagrams,
                               "globalActionsSupported": True})
        elif path.endswith("/media/ticket"):
            tickets.append(route.request.method)
            route.fulfill(json={"instanceId": "phone", "port": 4443, "namespace": "room-media",
                               "path": "/api/v1/remote-control/media/moq", "ticket": "b" * 64,
                               "catalogTrack": "catalog"})
        elif path.endswith("/actions/global"):
            actions.append(route.request.post_data_json)
            route.fulfill(json={"status": "completed"})
        elif path == "/generated/relay-moq.js":
            route.fulfill(body=STUB.replace("__IDR__", IDR).replace("__OPUS__", OPUS),
                          content_type="application/javascript")
        else:
            asset = ROOT / "web" / ("phone-control.html" if path == "/phone-control" else path.lstrip("/"))
            assert asset.is_relative_to(ROOT / "web") and asset.is_file(), path
            route.fulfill(body=asset.read_bytes(), content_type=mimetypes.guess_type(str(asset))[0] or "text/plain")

    page.route(ORIGIN + "/**", route_request)
    page.goto(URL)
    expect(page.locator("#screen")).to_be_visible()
    assert page.locator("#videoTransportStatus").text_content() == "HTTPS" and tickets == []
    return page, errors, tickets, actions


def blocked_udp_falls_back_without_blocking_home(browser):
    page, errors, tickets, actions = start(browser, blocked=True)
    page.locator("#openPanel").click()
    page.locator("#mediaTransport").select_option("moq")
    page.locator("#closePanel").click()
    page.wait_for_function("viewerTest.opens === 1")
    page.locator('[data-global-action="HOME"]').click()
    expect(page.locator("#action")).to_have_text("主屏已完成")
    assert len(actions) == 1 and actions[0]["action"] == "HOME"
    expect(page.locator("#videoTransportStatus")).to_have_text("HTTPS（已从 MoQ 回退）", timeout=6500)
    expect(page.locator("#screen")).to_be_visible()
    assert tickets == ["POST"] and page.evaluate("viewerTest.closes") == 1
    assert not errors, errors
    page.close()


def audio_stays_on_moq_when_video_stalls(browser):
    page, errors, tickets, _ = start(browser, blocked=False)
    page.locator("#openPanel").click()
    page.locator("#mediaTransport").select_option("moq")
    expect(page.locator("#videoTransportStatus")).to_have_text("MoQ")
    page.locator("#sound").click()
    expect(page.locator("#audioStatus")).to_have_text("正在播放手机声音")
    assert page.locator("#audioTransportStatus").text_content() == "MoQ"
    assert tickets == ["POST"] and page.evaluate("viewerTest.opens") == 1
    page.evaluate("viewerTest.pauseVideo = true")
    expect(page.locator("#videoTransportStatus")).to_have_text("HTTPS（已从 MoQ 回退）", timeout=6500)
    assert page.locator("#audioTransportStatus").text_content() == "MoQ"
    page.wait_for_function("viewerTest.stops.includes('video')")
    assert page.evaluate("viewerTest.closes") == 0
    page.locator("#sound").click()
    page.wait_for_function("viewerTest.stops.includes('audio') && viewerTest.closes === 0")
    page.locator("#mediaTransport").select_option("https")
    page.wait_for_function("viewerTest.closes === 1")
    assert not errors, errors
    page.close()

def datagram_preference_uses_catalog_and_preserves_stream_only_rooms(browser):
    page,errors,tickets,_=start(browser,blocked=False,datagrams=True)
    page.locator("#openPanel").click()
    page.locator("#mediaTransport").select_option("datagram")
    expect(page.locator("#videoTransportStatus")).to_have_text("MoQ Datagram")
    page.locator("#sound").click()
    expect(page.locator("#audioTransportStatus")).to_have_text("MoQ Datagram")
    assert tickets==["POST"] and page.evaluate("viewerTest.opens")==1
    assert not errors,errors
    page.close()
    page,errors,_,_=start(browser,blocked=False)
    page.locator("#openPanel").click()
    page.locator("#mediaTransport").select_option("datagram")
    expect(page.locator("#videoTransportStatus")).to_have_text("MoQ")
    assert not errors,errors
    page.close()


if __name__ == "__main__":
    with sync_playwright() as p:
        browser = p.chromium.launch(
            executable_path="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            headless=True, args=["--no-proxy-server"],
        )
        blocked_udp_falls_back_without_blocking_home(browser)
        audio_stays_on_moq_when_video_stalls(browser)
        datagram_preference_uses_catalog_and_preserves_stream_only_rooms(browser)
        browser.close()
    print("PASS blocked_udp_falls_back_without_blocking_home")
    print("PASS audio_stays_on_moq_when_video_stalls")
    print("PASS datagram_preference_uses_catalog_and_preserves_stream_only_rooms")
