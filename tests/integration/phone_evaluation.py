"""Launched from weaknet_browser_compares_real_transports_and_exports_loss."""
import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
from urllib.parse import urlsplit
from playwright.sync_api import expect, sync_playwright

origin = os.environ["HUB_TEST_ORIGIN"]
assert urlsplit(origin).hostname == "127.0.0.1"
cert = os.environ["HUB_TEST_TLS_CERT"]
pub = subprocess.check_output(["openssl","x509","-in",cert,"-pubkey","-noout"])
def digest(data):
    return base64.b64encode(hashlib.sha256(data).digest()).decode()
pin = digest(subprocess.check_output(["openssl","pkey","-pubin","-outform","DER"],input=pub))
fingerprint = digest(subprocess.check_output(["openssl","x509","-in",cert,"-outform","DER"]))
with sync_playwright() as p, p.chromium.launch(
    executable_path="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    headless=True, args=["--no-proxy-server","--ignore-certificate-errors-spki-list="+pin]
) as browser:
    page=browser.new_page(viewport={"width":390,"height":844})
    page.add_init_script("""const Native=WebTransport;window.WebTransport=class extends Native{
        constructor(url,opts){super(url,{...opts,serverCertificateHashes:[{algorithm:"sha-256",
        value:Uint8Array.from(atob("%s"),c=>c.charCodeAt(0))}]})}}""" % fingerprint)
    requests=[];errors=[]
    page.on("request",lambda r:requests.append(urlsplit(r.url).path))
    page.on("pageerror",lambda e:errors.append(str(e)))
    page.goto(origin+"/phone-evaluation?room=bench#token="+os.environ["HUB_TEST_TOKEN"])
    expect(page.locator("#status")).to_contain_text("手机已就绪")
    for key,value in {"warmupS":"0","durationS":"3","sourceFps":"20"}.items():
        page.locator("#"+key).fill(value)
    page.locator("#compare").click()
    try:
        expect(page.locator("#history tr")).to_have_count(2,timeout=35000)
    except AssertionError:
        print("Browser:",page.locator("#message").text_content(),errors,flush=True)
        raise
    page.get_by_label("Hub → 浏览器 丢包 %",exact=True).fill("100")
    page.locator("#protocol").select_option("datagram")
    page.locator("#repairUp").uncheck();page.locator("#repairDown").uncheck()
    page.locator("#start").click()
    expect(page.locator("#history tr")).to_have_count(3,timeout=18000)
    page.get_by_label("Hub → 浏览器 丢包 %",exact=True).fill("0")
    page.get_by_label("手机 → Hub 丢包 %",exact=True).fill("100")
    page.locator("#start").click()
    expect(page.locator("#history tr")).to_have_count(4,timeout=20000)
    page.get_by_label("手机 → Hub 丢包 %",exact=True).fill("0")
    page.locator("#start").click()
    expect(page.locator("#history tr")).to_have_count(5,timeout=18000)
    with page.expect_download() as event: page.locator("#download").click()
    text=Path(event.value.path()).read_text()
    assert os.environ["HUB_TEST_TOKEN"] not in text
    runs=json.loads(text)["runs"]
    for r,protocol in zip(runs,["stream","datagram","datagram","datagram","datagram"], strict=True):
        assert r.get("track",{}).get("transport")==protocol,r
    for r in [*runs[:2],runs[-1]]:
        assert r["outcome"]=="完成" and r["metrics"]["drawnFrames"]>20,r
        assert r["clockStatus"]=="verified" and r["metrics"]["latencyP95Ms"] is not None,r
        assert all(d["forwarded"]>0 and d["randomDrop"]==0 for d in r["network"]["directions"]),r
    r=runs[2]
    assert r["outcome"]=="无画面" and r["metrics"]["drawnFrames"]==0,r
    counts=r["network"]["directions"]
    assert counts[3]["randomDrop"]>0 and counts[3]["forwarded"]==0 and counts[0]["forwarded"]>0,counts
    up=runs[3]
    assert up["metrics"]["drawnFrames"]==0 and up["network"]["directions"][0]["randomDrop"]>0,up
    assert up["network"]["directions"][0]["forwarded"]==0 and up["network"]["directions"][3]["randomDrop"]==0,up
    assert runs[-1]["network"]["upstreamRepairFragments"]==0
    assert runs[-1]["network"]["downstreamRepairFragments"]==0
    page.locator("#seed").fill("99")
    page.locator("#load").set_input_files({"name":"run.json","mimeType":"application/json","buffer":text.encode()})
    expect(page.locator("#seed")).to_have_value("42")
    page.locator("#durationS").fill("10")
    page.locator("#start").click()
    expect(page.locator("#message")).to_contain_text("采样",timeout=12000)
    page.locator("#stop").click()
    expect(page.locator("#history tr")).to_have_count(6,timeout=8500)
    assert "已停止" in page.locator("#history tr").first.text_content()
    assert not any(path.endswith("/screen/video") for path in requests),requests
    assert not errors,errors
    print("PASS two real QUIC hops, strict Stream/Datagram, 100% loss on each hop, restored baseline, export")
