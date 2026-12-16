import {open} from "/generated/relay-moq.js";
import {mediaPacket, VideoLatency, drawGapMetrics} from "/phone-stream.js";

const $=id=>document.getElementById(id), now=()=>performance.now();
const url=new URL(location.href), fragment=new URLSearchParams(url.hash.slice(1));
$("room").value=url.searchParams.get("room")||"";
$("token").value=fragment.get("token")||"";
const directions=["手机 → Hub","Hub → 手机","浏览器 → Hub","Hub → 浏览器"];
const columns=[["delayMs","延迟 ms",3000,1],["jitterMs","抖动 ±ms",1000,1],
    ["loss","丢包 %",100,.01],["rateKbps","限速 kb/s",1000000,1],["queueKiB","队列 KiB",512,1]];
const rows=[];
for(const [i,name] of directions.entries()){
    if(!(i%2)){
        const box=document.createElement("div");box.className="hop";
        const title=document.createElement("h3");title.textContent=i?"第二跳 · Hub 与浏览器":"第一跳 · 手机与 Hub";
        box.append(title);$("hops").append(box);
    }
    const box=$("hops").lastElementChild, title=document.createElement("p"), grid=document.createElement("div");
    title.textContent=name;grid.className="dir";box.append(title,grid);const fields={};rows.push(fields);
    for(const [key,label,max,step] of columns){
        const wrapper=document.createElement("label"),input=document.createElement("input");
        wrapper.textContent=label;Object.assign(input,{type:"number",min:key==="queueKiB"?4:0,max,step,required:true});
        input.setAttribute("aria-label",name+" "+label);wrapper.append(input);grid.append(wrapper);fields[key]=input;
    }
}
function preset(){
    const v=$("preset").value;
    rows.forEach((r,i)=>{
        const weak=v==="both"||(v==="up"&&i<2)||(v==="down"&&i>=2);
        [r.delayMs.value,r.jitterMs.value,r.loss.value,r.rateKbps.value,r.queueKiB.value]=weak?[40,10,2,2000,64]:[0,0,0,0,256];
    });
}
$("apply").onclick=preset;preset();
let access,info,job,batch=false,cancelBatch=false;const results=[];
const errors={evaluation_room_required:"这是普通房间。请在 Hub 的房间管理页创建一个评测专用房间。",
    evaluation_not_ready:"评测连接尚未就绪，请确认手机通过评测端口接入，再重新检查连接。",
    unauthorized:"房间 ID 或控制端令牌不正确。",evaluation_busy:"已有评测正在进行。",device_offline:"手机尚未上线。",
    phone_repair_switch_unsupported:"手机尚不支持关闭第一跳补发，请更新手机或启用该项。"};
function controls(){
    const busy=!!job||batch, dg=$("protocol").value==="datagram";
    $("controls").disabled=busy;$("stop").disabled=!busy;$("start").disabled=busy||!info?.deviceReady;
    $("compare").disabled=$("start").disabled;$("repairUp").disabled=!dg;$("repairDown").disabled=!dg;
    for(const el of $("credentials").elements)el.disabled=busy;
    $("download").disabled=!results.length;
}
function profile(protocol=$("protocol").value){
    const result={protocol,repairUp:protocol==="datagram"&&$("repairUp").checked,repairDown:protocol==="datagram"&&$("repairDown").checked,
        directions:rows.map(r=>({delayMs:+r.delayMs.value,jitterMs:+r.jitterMs.value,lossBp:Math.round(+r.loss.value*100),
            rateKbps:+r.rateKbps.value,queueKib:+r.queueKiB.value}))};
    for(const id of ["seed","warmupS","durationS","sourceFps","timelyMs"])result[id]=+$(id).value;
    return result;
}
async function api(path,options={},signal){
    const r=await fetch(access.base+path,{cache:"no-store",credentials:"omit",...options,signal,
        headers:{Authorization:"Bearer "+access.token,...(options.body?{"Content-Type":"application/json"}:{})}});
    const json=await r.json().catch(()=>({}));
    if(!r.ok)throw Error(errors[json.code]||json.code||("HTTP "+r.status));
    return json;
}
async function check(){
    info=null;controls();
    const room=$("room").value.trim(),token=$("token").value.trim();
    if(!/^[\w-]{1,64}$/.test(room)||!/^[\da-f]{64}$/i.test(token)){ $("status").textContent="请填写房间 ID 和控制端令牌。";return;}
    const a=access={base:"/api/v1/remote-control/rooms/"+encodeURIComponent(room),token};
    try{
        const v=await api("/evaluation");if(a!==access)return;
        if(!window.WebTransport||!window.VideoDecoder)throw Error("此浏览器不支持 WebTransport 或 H.264 WebCodecs。");
        info=v;$("status").textContent="评测 UDP "+v.port+" · "+(v.deviceReady?"手机已就绪":"等待手机接入")+" · "+
            (v.busy?"已有一轮正在进行":v.repairConfigurable?"可分别切换两跳补发":"当前手机第一跳使用默认补发");
    }catch(e){if(a===access)$("status").textContent=e.message;}
    controls();
}
$("credentials").onsubmit=e=>{e.preventDefault();void check();};
for(const id of ["room","token"])$(id).oninput=()=>{if(!job){info=access=null;controls();}};
$("protocol").onchange=controls;
function sleep(ms,signal){
    return new Promise((resolve,reject)=>{
        function end(){clearTimeout(t);signal?.removeEventListener("abort",end);signal?.aborted?reject(signal.reason):resolve();}
        const t=setTimeout(end,ms);
        signal?.addEventListener("abort",end,{once:true});if(signal?.aborted)end();
    });
}
function deadline(ms,signal){return AbortSignal.any([signal,AbortSignal.timeout(ms)]);}
async function calibrate(instance,signal,tries){
    const clock=new VideoLatency();
    for(let i=0;i<tries;i++){
        if(i)await sleep(2100,signal);
        const start=now();
        try{const reply=await api("/clock",{method:"POST"},deadline(1500,signal));
            clock.calibrate(reply,instance,start,now());}catch{signal.throwIfAborted();}
    }
    return clock.best(now())??null;
}
function until(promise,signal){
    signal.throwIfAborted();
    return new Promise((resolve,reject)=>{
        const abort=()=>reject(signal.reason);
        signal.addEventListener("abort",abort,{once:true});
        Promise.resolve(promise).then(resolve,reject).finally(()=>signal.removeEventListener("abort",abort));
    });
}
const round=n=>Math.round(n*10)/10;
const percentile=(a,q)=>a.length?round(a[Math.ceil(q*a.length)-1]):null;
function summarize(m, end, cfg, calibrated){
    const start=m.start+cfg.warmupS*1000, stop=Math.max(start,Math.min(end,start+cfg.durationS*1000));
    const draws=m.draws.filter(f=>f.at>=start&&f.at<stop), elapsed=stop-start;
    const lat=calibrated?draws.map(f=>f.latency).filter(Number.isFinite).sort((a,b)=>a-b):[];
    const drawOffsetsMs=draws.map(f=>f.at-start);
    return {sampleMs:round(elapsed),receivedFrames:m.received,decodedFrames:m.decoded,drawnFrames:draws.length,
        invalidLatencyFrames:draws.length-lat.length,decoderQueueDrops:m.queueDrops,
        awaitingKeyDrops:m.keyDrops,discontinuities:m.discontinuities,keyRequests:m.keyRequests,
        firstDrawMs:m.first===null?null:round(m.first-m.start), drawnFps:elapsed?round(draws.length*1000/elapsed):null,
        timelyPercent:elapsed&&calibrated&&(lat.length||!draws.length)?round(100*lat.filter(v=>v<=cfg.timelyMs).length/(cfg.sourceFps*elapsed/1000)):null,
        latencyP50Ms:percentile(lat,.5),latencyP95Ms:percentile(lat,.95),latencyP99Ms:percentile(lat,.99),
        ...drawGapMetrics(drawOffsetsMs,elapsed),drawOffsetsMs,recoveryMs:m.recoveries.map(round)};
}
function add(result){
    results.push(result);if(results.length>24)results.shift();
    const m=result.metrics||{}, row=document.createElement("tr"), fmt=(v,s="")=>v==null?"—":v+s;
    for(const t of [result.profile.protocol+" / "+result.outcome,fmt(m.drawnFps),fmt(m.timelyPercent,"%"),
        fmt(m.latencyP50Ms)+" / "+fmt(m.latencyP95Ms," ms"),fmt(m.stalls),fmt(m.firstDrawMs," ms")]){
        const c=document.createElement("td");c.textContent=t;row.append(c);
    }
    $("history").prepend(row);if($("history").children.length>24)$("history").lastElementChild.remove();
    $("details").textContent=JSON.stringify(result,null,2);controls();
}
async function trial(cfg){
    const abort=new AbortController(), signal=abort.signal;const j=job={abort};controls();
    const result={schemaVersion:1,startedAt:new Date().toISOString(),profile:cfg,
        directionOrder:directions,frameAssemblyMs:200,clockBefore:null,clockAfter:null,network:null,metrics:null};
    const m={draws:[],start:0,first:null,received:0,decoded:0,queueDrops:0,keyDrops:0,
        discontinuities:0,keyRequests:0,recoveries:[]};
    let ticket,transport,decoder,epoch="",lostAt=null,ended,secondsTimer,unobserve;
    const measured=()=>m.start && now()>=m.start+1000*cfg.warmupS && now()<m.start+1000*(cfg.warmupS+cfg.durationS);
    const reset=()=>{if(decoder?.state!=="closed")decoder?.close();decoder=null;};
    const fail=reason=>{if(!signal.aborted)abort.abort(reason instanceof Error?reason:Error(String(reason)));};
    try{
        $("message").textContent="正在预留两跳连接，尚未注入网损…";
        // A response lost after a successful reservation is reclaimed by the Hub lease.
        ticket=await api("/evaluation",{method:"POST",body:JSON.stringify(cfg)},deadline(8000,signal));
        result.upstreamRepairMode=ticket.upstreamRepairMode;
        const endpoint=new URL(location.origin);endpoint.port=String(ticket.port);endpoint.pathname=ticket.path;
        let lastKey=-Infinity;
        const requestKey=()=>{if(now()-lastKey<150)return;lastKey=now();if(measured())m.keyRequests++;
            void api("/media/keyframe",{method:"POST"},signal).catch(()=>{});};
        transport=await until(open({url:endpoint,ticket:ticket.ticket,namespace:ticket.namespace,catalogTrack:ticket.catalogTrack,
            signal,requestKey}),deadline(7500,signal));
        const catalog=await until(new Promise(resolve=>{unobserve=transport.observe(resolve);}),deadline(5000,signal));
        const track=catalog.tracks.find(t=>t.kind==="video"&&t.primary&&t.transport===cfg.protocol);
        if(!track)throw Error("设备目录未提供所选协议的主视频轨。");
        result.track={name:track.name,sourceId:track.sourceId,transport:track.transport};
        $("message").textContent="正在无注入条件下校时…";
        result.clockBefore=await calibrate(ticket.instanceId,signal,2);
        await api("/evaluation/"+ticket.runId,{method:"POST"},deadline(4000,signal));
        m.start=now();let stage="";const ctx=$("screen").getContext("2d",{alpha:false});
        const gap=()=>{if(measured()){m.discontinuities++;lostAt??=now();}reset();};
        secondsTimer=setInterval(()=>{
            const t=(now()-m.start)/1000, warm=t<cfg.warmupS;
            stage=(warm?"预热":"采样")+" · "+cfg.protocol+" · 剩余 "+Math.max(0,Math.ceil((warm?cfg.warmupS:cfg.warmupS+cfg.durationS)-t))+" 秒";
            $("message").textContent=stage+" · 已绘制 "+m.draws.length+" 帧";
        },200);
        const read=transport.read("video",signal,async packet=>{
            const {meta,timestamp,data}=mediaPacket(packet,ticket.instanceId,"frame");
            if(measured())m.received++;
            if(!/^avc1\.[a-f\d]{6}$/i.test(meta.codec)||!Number.isInteger(meta.width)||!Number.isInteger(meta.height)
                ||meta.width<1||meta.height<1||meta.width>8192||meta.height>8192)throw Error("不支持的视频格式");
            const generation=JSON.stringify([meta.generation,meta.codec,meta.width,meta.height,meta.screenEpoch]);
            if(generation!==epoch){reset();epoch=generation;result.format={codec:meta.codec,width:meta.width,height:meta.height};}
            if(!decoder){
                if(!meta.keyFrame){if(measured())m.keyDrops++;return;}
                const d=new VideoDecoder({error:fail,output(frame){
                    try{
                        if(signal.aborted||decoder!==d)return;
                        if(measured())m.decoded++;
                        const canvas=$("screen");
                        if(canvas.width!==frame.displayWidth||canvas.height!==frame.displayHeight){
                            canvas.width=frame.displayWidth;canvas.height=frame.displayHeight;
                        }
                        ctx.drawImage(frame,0,0);const at=now();m.first??=at;
                        const c=result.clockBefore, delta=c?at-frame.timestamp/1000-c.offset:null;
                        m.draws.push({at,latency:c&&delta>=-c.error-1?Math.max(0,delta):null});
                        if(lostAt!==null){m.recoveries.push(at-lostAt);lostAt=null;}
                    }finally{frame.close();}
                }});
                decoder=d;d.configure({codec:meta.codec,codedWidth:meta.width,codedHeight:meta.height,optimizeForLatency:true});
            }
            if(decoder.decodeQueueSize>=24){if(measured())m.queueDrops++;gap();requestKey();return;}
            decoder.decode(new EncodedVideoChunk({type:meta.keyFrame?"key":"delta",timestamp,data}));
        },gap,{preference:cfg.protocol,strict:true,sourceId:track.sourceId,onTrack(t){
            if(!t||t.name!==track.name)throw Error("评测轨道已移除或改变");
        }});
        await Promise.race([read.then(()=>{throw Error("媒体连接提前结束");}),sleep((cfg.warmupS+cfg.durationS)*1000,signal)]);
        result.outcome=m.first===null?"无画面":"完成";
    }catch(e){result.outcome=j.manual?"已停止":"失败";result.reason=j.manual?"用户停止":String(e?.message||"连接结束");}
    finally{
        ended=now();clearInterval(secondsTimer);
        // Stop shaping before closing the authenticated viewer so planned completion
        // is distinguishable from an unsolicited disconnect in the server report.
        if(ticket){
            try{result.network=await api("/evaluation/"+ticket.runId,{method:"DELETE",keepalive:true},AbortSignal.timeout(6500));}
            catch{result.network={phase:"unknown"};}
        }
        // The relay reader owns its transport until this signal is aborted.
        abort.abort();unobserve?.();reset();
        if(ticket&&m.start&&!document.hidden){
            try{result.clockAfter=await calibrate(ticket.instanceId,AbortSignal.timeout(3500),1);}catch{}
        }
        const a=result.clockBefore,b=result.clockAfter;
        result.clockStatus=!a?"uncalibrated":!b?"postcheck_missing":
            Math.abs(a.offset-b.offset)>a.error+b.error+2?"drift":"verified";
        if(m.start)result.metrics=summarize(m,ended,cfg,result.clockStatus==="verified");
        if(["完成","无画面"].includes(result.outcome)&&result.network?.phase!=="stopped"){result.outcome="失败";result.reason="服务端未确认本轮正常结束";}
        add(result);job=null;controls();
        $("message").textContent=result.outcome+" · "+(result.reason||cfg.protocol)+"，结果已保留在本页。";
    }
    return result;
}
$("experiment").onsubmit=e=>{e.preventDefault();if(!job&&!batch&&info?.deviceReady)void trial(profile());};
$("compare").onclick=async()=>{
    if(job||batch||!info?.deviceReady||!$("experiment").reportValidity())return;
    batch=true;cancelBatch=false;controls();
    try{await trial(profile("stream"));if(!cancelBatch&&!document.hidden)await trial(profile("datagram"));}
    finally{batch=false;controls();}
};
function stop(){cancelBatch=true;if(job){job.manual=true;job.abort.abort(Error("已停止"));}}
$("stop").onclick=stop;addEventListener("pagehide",stop);
document.addEventListener("visibilitychange",()=>{if(document.hidden)stop();});
$("download").onclick=()=>{
    const object=URL.createObjectURL(new Blob([JSON.stringify({schemaVersion:1,runs:results},null,2)],{type:"application/json"}));
    const a=document.createElement("a");a.href=object;a.download="hub-weaknet-"+Date.now()+".json";a.click();setTimeout(()=>URL.revokeObjectURL(object),1000);
};
$("load").onchange=async e=>{
    try{
        const file=e.target.files[0];if(!file||file.size>2_000_000)throw Error();
        const v=JSON.parse(await file.text()), c=v.runs?.at(-1)?.profile;
        if(v.schemaVersion!==1||!c||c.directions?.length!==4||!["stream","datagram"].includes(c.protocol))throw Error();
        for(const id of ["seed","warmupS","durationS","sourceFps","timelyMs","protocol"])$(id).value=c[id];
        for(const id of ["repairUp","repairDown"])$(id).checked=c[id]===true;
        c.directions.forEach((d,i)=>{for(const [key] of columns)rows[i][key].value=key==="loss"?d.lossBp/100:key==="queueKiB"?d.queueKib:d[key];});
        if(!$("experiment").reportValidity())throw Error();
        $("message").textContent="已载入最近一轮配置。";
    }catch{$("message").textContent="无法载入配置，请选择本页导出的有效 JSON。";}
    e.target.value="";controls();
};
controls();if($("token").value)void check();
