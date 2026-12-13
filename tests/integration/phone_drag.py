"""Run from the ignored Rust browser_drags_before_lift_over_webtransport test."""
import base64
import hashlib
import os
import subprocess
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright

from phone_latency import FIXTURE, IDR


def main():
    origin = os.environ["HUB_TEST_ORIGIN"]
    cert = os.environ["HUB_TEST_TLS_CERT"]
    assert urlsplit(origin).hostname == "127.0.0.1"
    pubkey = subprocess.check_output(["openssl", "x509", "-in", cert, "-pubkey", "-noout"])
    spki = subprocess.check_output(["openssl", "pkey", "-pubin", "-outform", "DER"], input=pubkey)
    pin = base64.b64encode(hashlib.sha256(spki).digest()).decode()
    with sync_playwright() as p:
        with p.chromium.launch(
            executable_path="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            headless=True, args=["--no-proxy-server", f"--ignore-certificate-errors-spki-list={pin}"],
        ) as browser:
            page = browser.new_page(viewport={"width":450,"height":800})
            # Fixed local frames; actions and gestures use the unmodified browser
            # code against the real HTTPS and WebTransport endpoints.
            page.add_init_script(FIXTURE.replace("__IDR__", IDR))
            page.add_init_script("""
                const Native = WebTransport;
                window.testWebTransport = [];
                window.WebTransport = class extends Native {
                    constructor(...args) {
                        args[1] = {...args[1], serverCertificateHashes: [{
                            algorithm: "sha-256",
                            value: Uint8Array.from(atob("%s"), c => c.charCodeAt(0)),
                        }]};
                        super(...args);
                        testWebTransport.push("created");
                        this.ready.then(() => testWebTransport.push("ready"),
                            e => testWebTransport.push(e.message));
                        this.closed.catch(e => testWebTransport.push(e.message));
                    }
                };
            """ % base64.b64encode(hashlib.sha256(subprocess.check_output(
                ["openssl", "x509", "-in", cert, "-outform", "DER"]
            )).digest()).decode())
            browser_errors = []
            requests = []
            page.on("pageerror", lambda error: browser_errors.append(error.name))
            page.on("response", lambda r: requests.append(r.status)
                    if urlsplit(r.url).path.endswith("/control/ticket") else None)
            page.goto(f"{origin}/phone-control?room=drag#token=" + os.environ["HUB_TEST_TOKEN"])
            canvas = page.locator("#screen")
            expect(canvas).to_be_visible(timeout=6000)
            try:
                page.wait_for_function(
                    "document.querySelector('#gestureHint').textContent === '可点击、长按或持续拖动，松手时释放。'",
                    timeout=5500,
                )
            except Exception as exc:
                raise RuntimeError((requests, browser_errors, page.evaluate("testWebTransport"))) from exc
            assert page.locator("#videoTransportStatus").text_content() == "HTTPS"
            bounds = canvas.bounding_box()
            y = bounds["y"] + bounds["height"] * .4
            def x(f):
                return bounds["x"] + bounds["width"] * f

            page.mouse.move(x(.3), y)
            page.mouse.down()
            page.mouse.move(x(.3) + 3, y)
            page.wait_for_timeout(820)
            page.mouse.up()
            page.wait_for_timeout(200)

            page.mouse.move(x(.15), y)
            page.mouse.down()
            page.mouse.move(x(.55), y, steps=8)
            page.wait_for_timeout(200)
            page.mouse.move(x(.85), y)
            page.mouse.up()
            page.wait_for_timeout(200)

            page.mouse.move(x(.15), y)
            page.mouse.down()
            page.wait_for_timeout(150)
            page.close()
            assert not browser_errors, browser_errors
            print("PASS Chromium used WebTransport control with HTTPS video, then closed mid-drag")


if __name__ == "__main__":
    main()
