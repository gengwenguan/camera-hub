"""Run matched real-device trials on an isolated Hub room. Credentials via a private JSON file."""
import argparse
import hashlib
import json
import math
import os
import random
import sys
import time
from pathlib import Path
from urllib.parse import urlencode, urlsplit
from playwright.sync_api import sync_playwright, expect

# delay ms, uniform jitter +/-ms, random loss in basis points, kb/s, queue KiB
Z=(0,0,0,0,256)
CASES={
    "clean":[Z,Z,Z,Z],
    "up_wifi":[(23,16,100,2400,64),(12,6,20,512,32),Z,Z],
    "down_cell":[Z,Z,(16,10,40,512,32),(37,26,150,2000,64)],
    "dual":[(24,16,80,1800,64),(15,8,30,400,32),(16,10,30,400,32),(35,22,120,1600,64)],
    "queue":[Z,Z,(22,12,20,256,24),(48,22,50,640,48)],
}

def profile(case,seed,proto,duration,warm):
    return dict(protocol=proto,repairUp=proto=="datagram",repairDown=proto=="datagram",
        sourceFps=30,timelyMs=200,seed=seed,warmupS=warm,durationS=duration,
        directions=[dict(zip(("delayMs","jitterMs","lossBp","rateKbps","queueKib"),x)) for x in CASES[case]])

INIT="""(() => {
 const draw=CanvasRenderingContext2D.prototype.drawImage;
 window.benchDraws=[];window.benchFragments=[];
 CanvasRenderingContext2D.prototype.drawImage=function(...args){
   const r=draw.apply(this,args);
   if(this.canvas.id==="screen" && typeof args[0]?.timestamp==="number"){
     window.benchDraws.push([performance.now(),args[0].timestamp]);
   }
   return r;
 };
})()"""

def trace_metrics(r,trace):
    m=r.get("metrics") or {}; first=m.get("firstDrawMs"); out={}
    if not trace or first is None:return out
    start=trace[0][0]-first+1000*r["profile"]["warmupS"]
    end=start+m["sampleMs"]; rows=[v for v in trace if start<=v[0]<end]
    gaps=[b[0]-a[0] for a,b in zip(rows,rows[1:])]
    quant=lambda a,q: round(sorted(a)[max(0,math.ceil(len(a)*q)-1)],2) if a else None
    out.update(drawTraceFrames=len(rows),intervalP95Ms=quant(gaps,.95),intervalP99Ms=quant(gaps,.99),
        bunchedPairs=sum(x<8 for x in gaps),longGapPairs=sum(x>100 for x in gaps),
        nonmonotonicPresentation=sum(b[1]<=a[1] for a,b in zip(rows,rows[1:])))
    # Relative draw time and capture PTS only. No pixels, network IDs, tokens or URLs.
    if rows:out["timeline"]=[[round(t-start,2),round((p-rows[0][1])/1000,2)] for t,p in rows]
    return out

def schedule(cases,seeds,arms):
    for si,seed in enumerate(seeds):
        order=list(cases);random.Random(seed).shuffle(order)
        for ci,case in enumerate(order):
            shift=(si+ci)%len(arms)
            variants=arms[shift:]+arms[:shift]
            for a in variants:yield case,seed,a

def run(args):
    os.umask(0o077)
    if "candidate" in args.arms and not args.candidate_bundle:
        raise ValueError("candidate arm requires --candidate-bundle")
    cfg=json.loads(args.access.read_text()); origin=cfg["origin"].rstrip("/")
    assert urlsplit(origin).scheme=="https"
    link=origin+"/phone-evaluation?"+urlencode({"room":cfg["room"]})+"#"+urlencode({"token":cfg["token"]})
    args.output.mkdir(parents=True,exist_ok=True)
    if any(c not in CASES for c in args.cases):raise ValueError("Unknown case")
    todo=list(schedule(args.cases,args.seeds,args.arms))
    with sync_playwright() as p, p.chromium.launch(executable_path=args.chrome,headless=True,
            args=["--no-proxy-server","--disable-background-timer-throttling"]) as browser:
        for index,(case,seed,arm) in enumerate(todo):
            file=args.output/f"{case}-{seed}-{arm}.json"
            if file.exists():continue
            proto="stream" if arm=="stream" else "datagram"
            config=profile(case,seed,proto,args.duration,args.warmup)
            page=browser.new_page(viewport={"width":900,"height":780})
            events=[];page.on("request",lambda req:events.append("fallback") if urlsplit(req.url).path.endswith("/screen/video") else None)
            page.add_init_script(INIT); overrides={}; loaded=set()
            if arm=="old" and args.old_bundle:overrides["/generated/relay-moq.js"]=args.old_bundle.read_bytes()
            if arm=="candidate" and args.candidate_bundle:overrides["/generated/relay-moq.js"]=args.candidate_bundle.read_bytes()
            for path,source in overrides.items():
                def fulfill(route,_request,src=source,key=path):
                    loaded.add(key);route.fulfill(body=src,content_type="application/javascript")
                page.route(origin+path,fulfill)
            try:
                page.goto(link,wait_until="domcontentloaded",timeout=18000)
                expect(page.locator("#status")).to_contain_text("手机已就绪",timeout=12000)
                page.locator("#load").set_input_files({"name":"profile.json","mimeType":"application/json",
                    "buffer":json.dumps({"schemaVersion":1,"runs":[{"profile":config}]}).encode()})
                expect(page.locator("#message")).to_contain_text("已载入")
                page.locator("#start").click()
                expect(page.locator("#history tr")).to_have_count(1,timeout=(args.duration+args.warmup+32)*1000)
                r=json.loads(page.locator("#details").text_content());assert r["profile"]==config and not events
                if r.get("track"):assert r["track"]["transport"]==proto
                assert loaded==set(overrides), "requested receiver override was not loaded"
                trace=page.evaluate("window.benchDraws")
                if args.packet_traces and arm!="stream":
                    import gzip
                    pts=page.evaluate("window.benchFragments")
                    with gzip.open(args.output/f"{case}-{seed}-{arm}.fragments.gz","wt") as f:
                        json.dump(pts,f,separators=(",",":"))
                r["playout"]=trace_metrics(r,trace)
                r.update(case=case,arm=arm,round=index+1,chrome=browser.version,
                    bundleOverrideSha256=hashlib.sha256(next(iter(overrides.values()))).hexdigest() if overrides else None)
                output=json.dumps(r,allow_nan=False,ensure_ascii=False)
                assert cfg["token"] not in output and origin not in output
                file.write_text(output)
                m=r.get("metrics") or {}
                print(f"{index+1}/{len(todo)} {case}/{seed}/{arm} {r['outcome']} fps={m.get('drawnFps')} timely={m.get('timelyPercent')} p95={m.get('latencyP95Ms')} stalls={m.get('stalls')} gaps={m.get('discontinuities')} cal={r.get('clockStatus')}",flush=True)
                if not m and not args.keep_failures:raise RuntimeError("no measurement: "+str(r.get("reason")))
            except Exception as exc:
                # Do not print the fragment bearer, live address, or browser diagnostics containing URLs.
                print("FAILED",case,seed,arm,type(exc).__name__,flush=True);raise SystemExit(1) from None
            finally:page.close()

if __name__=="__main__":
    ap=argparse.ArgumentParser();ap.add_argument("--access",required=True,type=Path);ap.add_argument("--output",required=True,type=Path)
    ap.add_argument("--duration",type=int,default=12);ap.add_argument("--warmup",type=int,default=2)
    ap.add_argument("--cases",nargs="+",default=list(CASES));ap.add_argument("--seeds",nargs="+",type=int,default=[73,109,137])
    ap.add_argument("--arms",nargs="+",choices=["stream","old","candidate"],default=["stream","old"])
    ap.add_argument("--old-bundle",type=Path);ap.add_argument("--candidate-bundle",type=Path);ap.add_argument("--keep-failures",action="store_true")
    ap.add_argument("--packet-traces",action="store_true")
    ap.add_argument("--chrome",default="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
    run(ap.parse_args())
