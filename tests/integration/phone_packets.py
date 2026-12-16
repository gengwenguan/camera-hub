"""Launched by the ignored Rust room test; uses real raw QUIC -> Hub -> Chromium."""
import base64
import hashlib
import os
import subprocess
from playwright.sync_api import sync_playwright

origin=os.environ["HUB_TEST_ORIGIN"]
cert=os.environ["HUB_TEST_TLS_CERT"]
pubkey=subprocess.check_output(["openssl","x509","-in",cert,"-pubkey","-noout"])
spki=subprocess.check_output(["openssl","pkey","-pubin","-outform","DER"],input=pubkey)
pin=base64.b64encode(hashlib.sha256(spki).digest()).decode()
fingerprint=base64.b64encode(hashlib.sha256(subprocess.check_output(
    ["openssl","x509","-in",cert,"-outform","DER"])).digest()).decode()
with sync_playwright() as p:
    with p.chromium.launch(
        executable_path="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        headless=True,args=["--no-proxy-server",f"--ignore-certificate-errors-spki-list={pin}"]
    ) as browser:
        page=browser.new_page()
        page.expose_function("viewerReady",lambda:print("VIEWER_READY",flush=True))
        page.expose_function("firstFragment",lambda:print("FIRST_FRAGMENT",flush=True))
        page.expose_function("catalogPhase",lambda phase:print(phase,flush=True))
        page.add_init_script("""
            const Native=WebTransport;
            window.WebTransport=class extends Native {
                constructor(...args) {
                    args[1]={...args[1],serverCertificateHashes:[{algorithm:"sha-256",
                        value:Uint8Array.from(atob("%s"),c=>c.charCodeAt(0))}]};
                    super(...args);
                    const dg=this.datagrams;
                    const readable=dg.readable.pipeThrough(new TransformStream({
                        transform(bytes,stream) {
                            window.firstFragmentSeen ??= window.firstFragment();
                            stream.enqueue(bytes);
                        }
                    }));
                    Object.defineProperty(this,"datagrams",{value:new Proxy(dg,{
                        get(target,key) {
                            if(key==="readable")return readable;
                            const value=Reflect.get(target,key,target);
                            return typeof value==="function"?value.bind(target):value;
                        },
                        set(target,key,value) {return Reflect.set(target,key,value,target);}
                    })});
                }
            };
        """ % fingerprint)
        page.goto(origin+"/phone-control",wait_until="networkidle")
        page.evaluate("""async ({origin,token})=>{
            const response=await fetch(origin+"/api/v1/remote-control/rooms/packets/media/ticket",
                {method:"POST",headers:{Authorization:`Bearer ${token}`}});
            if(!response.ok)throw Error("ticket");
            const ticket=await response.json();
            if(ticket.catalogTrack!=="catalog")throw Error("Missing Catalog");
            const url=new URL(origin);url.port=ticket.port;url.pathname=ticket.path;
            const {open}=await import("/generated/relay-moq.js");
            const abort=new AbortController();
            const viewer=await open({url,namespace:ticket.namespace,catalogTrack:ticket.catalogTrack,
                ticket:ticket.ticket,signal:abort.signal});
            await window.viewerReady();
            let video=0,audio=0,fatal, removed=false, videoSubscriptions=0;
            const active=new AbortController();
            const receive=(kind)=>(bytes)=>{
                const n=new DataView(bytes.buffer,bytes.byteOffset).getUint32(0);
                const meta=JSON.parse(new TextDecoder().decode(bytes.subarray(4,4+n)));
                if(meta.instanceId!=="phone")throw Error("instance");
                if(kind==="video") {
                    if (!meta.keyFrame) throw Error("missing keyframe");
                    if (video === 0 && (bytes.length!==81920 || meta.timestampUs!=="1000000" ||
                        !bytes.slice(-4096).every(x=>x===0x55))) throw Error("assembled bytes");
                    if (video === 1 && meta.timestampUs!=="1120000") throw Error("wrong continued video");
                    video++;
                } else {
                    if(meta.codec!=="opus" || meta.timestampUs!==(audio === 0 ? "1010000" : "1100000"))throw Error("Opus");
                    audio++;
                }
            };
            const readers=["video","audio"].map(kind=>viewer.read(kind,active.signal,receive(kind),()=>{},
                {preference:"datagram",sourceId:kind === "audio" ? "audio" : undefined,onTrack(track) {
                    if (kind === "video") {
                        if (track?.transport !== "datagram" || ++videoSubscriptions !== 1) {
                            throw Error("Unchanged video was resubscribed");
                        }
                    } else if (!track) {
                        removed = true;
                        void window.catalogPhase("AUDIO_REMOVED");
                    } else if (track.transport !== (removed ? "stream" : "datagram")) {
                        throw Error("Wrong transport advertised for audio");
                    }
                }}).catch(e=>{
                if(!active.signal.aborted)fatal=e;
            }));
            try {
                let notified=false;
                for(const end=performance.now()+10000;performance.now()<end;) {
                    if(fatal)throw fatal;
                    if (!notified && video===1 && audio===1) {
                        notified=true;
                        await window.catalogPhase("INITIAL_MEDIA");
                    }
                    if(video===2 && audio===2 && removed)return;
                    await new Promise(r=>setTimeout(r,10));
                }
                throw Error("two-hop media timeout");
            } finally {active.abort();abort.abort();await Promise.all(readers);}
        }""",dict(origin=origin,token=os.environ["HUB_TEST_TOKEN"]))
        print("PASS 81920-byte frame, live audio replacement and uninterrupted Datagram video",flush=True)
