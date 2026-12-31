"""Browser regression for relay controls; uses built web assets and isolated API fixtures.

Run with a Python environment containing Playwright:
  python tests/integration/phone_actions.py --output /tmp/relay-actions-browser
"""
import argparse
import base64
import json
import mimetypes
from pathlib import Path
from urllib.parse import urlparse

from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[2]


def run(output):
    output.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            executable_path="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            headless=True, args=["--no-proxy-server"],
        )
        errors, results = [], []
        for mobile, legacy in [(False, False), (True, False), (False, True)]:
            context = browser.new_context(
                viewport={"width": 390 if mobile else 1100, "height": 844},
                has_touch=mobile,
            )
            page = context.new_page()
            page.on("pageerror", lambda error: errors.append(str(error)))
            jpeg = base64.b64decode(page.evaluate("""landscape => {
                const c = document.createElement('canvas');
                c.width = landscape ? 800 : 400; c.height = landscape ? 400 : 800;
                const g = c.getContext('2d'); g.fillStyle = '#345'; g.fillRect(0,0,c.width,c.height);
                g.fillStyle = '#ace'; g.fillRect(30,40,100,100);
                return c.toDataURL('image/jpeg').split(',')[1];
            }""", mobile))
            calls = []
            mode = {"fail": False, "held": None, "hold": False}
            status = {
                "connected": True, "instanceId": "fixture-instance",
                "snapshotSupported": True, "videoSupported": False, "audioSupported": False,
            }
            if not legacy:
                status.update(tapSupported=True, swipeSupported=True, globalActionsSupported=True)

            def route_request(route):
                path = urlparse(route.request.url).path
                if path.endswith("/status"):
                    route.fulfill(json=status)
                elif path.endswith("/screen/latest.jpg"):
                    route.fulfill(body=jpeg, content_type="image/jpeg", headers={
                        "X-Frame-Metadata": json.dumps({
                            "instanceId": "fixture-instance", "frameId": "fixture-frame",
                            "screenEpoch": "7",
                        }),
                    })
                elif "/actions/" in path:
                    calls.append({"path": path.rsplit("/", 1)[1], "body": route.request.post_data_json})
                    if mode["hold"]:
                        mode["held"] = route
                    elif mode["fail"]:
                        route.fulfill(status=504, json={"code": "action_outcome_unknown"})
                    else:
                        route.fulfill(json={"status": "completed"})
                else:
                    asset = ROOT / "web" / ("phone-control.html" if path == "/phone-control" else path.lstrip("/"))
                    assert asset.is_relative_to(ROOT / "web") and asset.is_file(), path
                    route.fulfill(body=asset.read_bytes(), content_type=mimetypes.guess_type(str(asset))[0] or "text/plain")

            page.route("https://relay.test/**", route_request)
            page.goto("https://relay.test/phone-control?room=test#token=" + "a" * 64)
            expect(page.locator("#screen")).to_be_visible()
            if mobile:
                expect(page.locator("body")).to_have_class("focus-mode rotated-view")
            back = page.locator('.tool-button[data-global-action="BACK"]')
            expect(back).to_be_disabled() if legacy else expect(back).to_be_enabled()

            def gesture(points, cancel=None):
                box = page.locator("#screen").bounding_box()
                absolute = [(box["x"] + x * box["width"], box["y"] + y * box["height"]) for x, y in points]
                page.mouse.move(*absolute[0])
                page.mouse.down()
                for point in absolute[1:]:
                    page.mouse.move(*point, steps=5)
                if cancel == "cancel":
                    page.locator("#screen").dispatch_event("pointercancel", {"pointerId": 1})
                elif cancel == "resize":
                    page.evaluate("dispatchEvent(new Event('resize'))")
                elif cancel == "multi":
                    page.locator("#screen").dispatch_event("pointerdown", {
                        "pointerId": 2, "isPrimary": False, "button": 0, "pointerType": "touch",
                    })
                page.mouse.up()

            def wait_count(count):
                expect(page.locator("#action")).to_contain_text("已完成")
                assert len(calls) == count, calls

            gesture([(0.3, 0.4)])
            wait_count(1)
            assert calls[-1]["path"] == "tap"
            expected = {"x": .4, "y": .7} if mobile else {"x": .3, "y": .4}
            assert all(abs(calls[-1]["body"]["point"][key] - value) < .015 for key, value in expected.items())
            assert calls[-1]["body"]["frameId"] == "fixture-frame"
            assert "screenEpoch" not in calls[-1]["body"]
            gesture([(.8, .5), (.2, .5)])
            if legacy:
                expect(page.locator("#action")).to_contain_text("未提供此操作")
                assert len(calls) == 1
            else:
                wait_count(2)
                swipe = calls[-1]["body"]
                assert calls[-1]["path"] == "swipe" and 80 <= swipe["durationMs"] <= 400
                expected_from, expected_to = ((.5, .2), (.5, .8)) if mobile else ((.8, .5), (.2, .5))
                for field, expected_point in [("from", expected_from), ("to", expected_to)]:
                    assert abs(swipe[field]["x"] - expected_point[0]) < .015
                    assert abs(swipe[field]["y"] - expected_point[1]) < .015
                gesture([(.5, .8), (.5, .2)])
                wait_count(3)
            count = len(calls)
            for cancel in ["cancel", "resize", "multi"]:
                gesture([(.2, .5), (.8, .5)], cancel=cancel)
                page.wait_for_timeout(80)
                assert len(calls) == count, cancel
            gesture([(.4, .4), (.8, .4), (.4, .4)])
            page.wait_for_timeout(80)
            assert len(calls) == count, "returning swipe became a tap"
            box = page.locator("#screen").bounding_box()
            point = (box["x"] + .3 * box["width"], box["y"] + .4 * box["height"])
            page.mouse.move(*point)
            page.mouse.down()
            page.mouse.move(point[0] + 3, point[1])
            page.wait_for_timeout(770)
            assert len(calls) == count, "fallback long press fired before release"
            page.mouse.up()
            if legacy:
                expect(page.locator("#action")).to_have_text("当前手机未提供此操作，请升级手机 App 后重新连接。")
                assert len(calls) == count
            else:
                count += 1
                expect(page.locator("#action")).to_have_text("长按已完成")
                assert len(calls) == count and calls[-1]["path"] == "swipe"
                press = calls[-1]["body"]
                assert press["from"] == press["to"]
                assert all(abs(press["from"][key] - value) < .015 for key, value in expected.items())
                assert 750 <= press["durationMs"] <= 1500
                assert press["frameId"] == "fixture-frame"
            if not legacy:
                if mobile:
                    page.locator("#floatNavToggle").click()
                    page.locator("#restoreControls").click()
                for name in ["BACK", "HOME", "RECENTS"]:
                    page.locator(f'.tool-button[data-global-action="{name}"]').click()
                    count += 1
                    wait_count(count)
                    assert calls[-1]["path"] == "global"
                    assert calls[-1]["body"]["action"] == name
                    assert calls[-1]["body"]["instanceId"] == "fixture-instance"
                    assert "frameId" not in calls[-1]["body"]
                mode["hold"] = True
                back.click()
                expect(back).to_be_disabled()
                assert mode["held"] is not None
                mode["held"].fulfill(json={"status": "completed"})
                mode["hold"] = False
                count += 1
                wait_count(count)
                expect(back).to_be_enabled()
                mode["fail"] = True
                back.click()
                expect(page.locator("#action")).to_contain_text("操作结果未知")
                page.wait_for_timeout(350)
                assert len(calls) == count + 1, "unknown action was retried"
            page.locator("#openPanel").click()
            page.locator("#disconnect").click()
            expect(back).to_be_disabled()
            results.append({"mobileRotated": mobile, "legacy": legacy, "actions": len(calls)})
            context.close()
        assert not errors, errors
        (output / "result.json").write_text(json.dumps({"scenarios": results, "pageErrors": errors}, indent=2))
        browser.close()
    print("PASS relay buttons, horizontal/vertical swipes, rotation, cancellation, busy, legacy and no retry")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, required=True)
    run(parser.parse_args().output)
