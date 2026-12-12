import { readRecords, mediaPacket, tapPoint } from "./phone-stream.js";

const $ = (id) => document.getElementById(id);
const canvas = $("screen"), ctx = canvas.getContext("2d", { alpha: false });
let session = null;
let pointer = null, feedbackTimer = null, panelTrigger = null;
let displayRatio = null, focusMode = false, orientationFocus = false, landscapeView = false, viewRotation = 0;
const viewportOrientation = matchMedia("(orientation: landscape)");
const panel = $("controlPanel");
const entry = new URL(location.href);
const fragment = new URLSearchParams(entry.hash.slice(1));
const shared = fragment.has("token") || entry.searchParams.has("token");
const access = {
    room: entry.searchParams.get("room") || "",
    token: fragment.get("token") ?? entry.searchParams.get("token") ?? "",
};
// Canonical links keep the bearer in the fragment, outside HTTP requests.
if (entry.searchParams.has("token")) {
    entry.searchParams.delete("token");
    entry.hash = new URLSearchParams({ token: access.token }).toString();
    history.replaceState(null, "", entry);
}
const validAccess = ({ room, token }) => /^[A-Za-z0-9_-]{1,64}$/.test(room) && /^[A-Fa-f0-9]{64}$/.test(token);
$("room").value = access.room;
if (shared) {
    $("connectForm").hidden = true;
    $("credentialHint").hidden = true;
    $("roomLabel").textContent = access.room || "—";
}
const supportedVideo = isSecureContext && typeof VideoDecoder === "function";
if (!supportedVideo) {
    $("mode").value = "snapshot";
    $("mode").options[0].disabled = true;
}

function setStatus(text, problem = false) {
    if ($("status").textContent !== text) $("status").textContent = text;
    $("empty").textContent = text;
    $("notice").textContent = problem && session?.picture ? text : "";
    $("connection").dataset.ready = String(Boolean(session?.picture));
    $("connectionText").textContent = !session ? "未连接" : session.picture ? "可控制" : problem ? "等待画面" : "连接中";
    $("modeSummary").textContent = `中继 · ${$("mode").value === "video" ? "视频" : "截图"}`;
}
function feedback(text, error = false) {
    clearTimeout(feedbackTimer);
    $("action").textContent = text;
    $("action").dataset.error = String(error);
    if (text) feedbackTimer = setTimeout(() => { $("action").textContent = ""; }, error ? 6000 : 2000);
}
function setFocusMode(enabled, automatic = false) {
    pointer = null;
    focusMode = enabled;
    orientationFocus = enabled && automatic;
    document.body.classList.toggle("focus-mode", enabled);
    $("restoreControls").hidden = !enabled;
    if (!enabled && document.fullscreenElement) void document.exitFullscreen().catch(() => {});
    if (!automatic) (enabled ? $("restoreControls") : $("focusMode")).focus();
}
function fitScreen() {
    const ratio = displayRatio ?? 9 / 20;
    const touchViewer = navigator.maxTouchPoints > 0 || matchMedia("(any-pointer: coarse)").matches;
    const landscape = touchViewer && (viewportOrientation.matches || displayRatio > 1);
    if (landscape !== landscapeView) {
        landscapeView = landscape;
        if (landscape && !focusMode) setFocusMode(true, true);
        else if (!landscape && orientationFocus) setFocusMode(false, true);
    }
    const rotation = focusMode && touchViewer && !viewportOrientation.matches && displayRatio > 1 ? 90 : 0;
    if (rotation !== viewRotation) {
        pointer = null;
        viewRotation = rotation;
        document.body.classList.toggle("rotated-view", rotation === 90);
    }
    const bounds = $("screenStage").getBoundingClientRect();
    const width = Math.min(rotation ? bounds.height : bounds.width, (rotation ? bounds.width : bounds.height) * ratio);
    $("screenShell").style.width = `${width}px`;
    $("screenShell").style.height = `${width / ratio}px`;
}
function updateViewport() {
    pointer = null;
    document.documentElement.style.setProperty("--viewport-height", `${visualViewport?.height ?? innerHeight}px`);
    document.documentElement.style.setProperty("--viewport-width", `${visualViewport?.width ?? innerWidth}px`);
    fitScreen();
}
function selectTab(name, focus = true) {
    for (const tab of document.querySelectorAll("[data-panel-tab]")) {
        const selected = tab.dataset.panelTab === name;
        tab.setAttribute("aria-selected", String(selected));
        tab.tabIndex = selected ? 0 : -1;
        $(tab.getAttribute("aria-controls")).hidden = !selected;
        if (selected && focus) tab.focus();
    }
    document.querySelector(".panel-body").scrollTop = 0;
}
function openPanel(name, trigger) {
    pointer = null;
    panelTrigger = trigger;
    if (!panel.open) panel.showModal();
    selectTab(name);
}
function resetMetrics(s) {
    s.metricsSince = performance.now();
    s.draws = [];
    s.bytes = [];
    renderMetrics();
}
function received(s, bytes) {
    const now = performance.now();
    s.bytes.push({ at: now, bytes });
    s.bytes = s.bytes.filter(sample => now - sample.at <= 3000);
}
function renderMetrics() {
    const s = session, now = performance.now();
    let fps = "—", bitrate = "—";
    if (s?.draws) {
        s.draws = s.draws.filter(at => now - at <= 3000);
        s.bytes = s.bytes.filter(sample => now - sample.at <= 3000);
        const seconds = Math.min(3, (now - s.metricsSince) / 1000);
        if (seconds >= .5) {
            fps = `${(s.draws.length / seconds).toFixed(1)} FPS`;
            const bps = s.bytes.reduce((sum, sample) => sum + sample.bytes, 0) * 8 / seconds;
            bitrate = bps >= 1e6 ? `${(bps / 1e6).toFixed(2)} Mbps` : `${Math.round(bps / 1000)} kbps`;
        }
    }
    $("liveFrameRate").textContent = $("frameRateStatus").textContent = fps;
    $("liveBitrate").textContent = $("bitrateStatus").textContent = bitrate;
}

const errors = {
    device_offline: "手机未连接到这个房间，请在手机 App 中检查 Hub 配置。",
    frame_unavailable: "手机尚不能截图，请开启系统屏幕捕获。",
    media_start_timeout: "未收到媒体，请检查手机的屏幕捕获授权后重试。",
    media_unavailable: "媒体暂不可用，请检查手机授权后重试。",
    media_not_supported: "这台手机不支持该媒体能力。",
    device_instance_changed: "手机服务已重启，请重新连接。",
    device_connection_changed: "房间设备已变化，请重新连接。",
    device_busy: "手机正处理其他动作，请稍后再试。",
    action_outcome_unknown: "点击结果未知，请先查看画面再决定是否再次操作。",
};

async function request(s, path, options = {}, signal = s.abort.signal) {
    const response = await fetch(`${s.base}${path}`, {
        ...options, signal, cache: "no-store", credentials: "omit",
        headers: { Authorization: `Bearer ${s.token}`, ...options.headers },
    });
    if (!response.ok) {
        const data = await response.json().catch(() => ({}));
        throw new Error(errors[data.code] || (response.status === 401
            ? "房间或控制端令牌不正确。" : `请求失败（HTTP ${response.status}）`));
    }
    return response;
}

function current(s) { return session === s && !s.abort.signal.aborted; }
function clearPicture(s) {
    pointer = null;
    s.picture = null;
    canvas.hidden = true;
    $("empty").hidden = false;
    $("liveMetrics").hidden = true;
    $("connection").dataset.ready = "false";
    $("resolutionStatus").textContent = "—";
}
function showPicture(s, image, meta) {
    if (!current(s)) return;
    const width = image.displayWidth || image.width, height = image.displayHeight || image.height;
    const resized = canvas.width !== width || canvas.height !== height;
    if (resized) { pointer = null; canvas.width = width; canvas.height = height; }
    ctx.drawImage(image, 0, 0, width, height);
    s.picture = { ...meta, drawnAt: performance.now() };
    s.lastFrame = performance.now();
    s.draws.push(s.lastFrame);
    s.draws = s.draws.filter(at => s.lastFrame - at <= 3000);
    canvas.hidden = false;
    $("empty").hidden = true;
    $("liveMetrics").hidden = false;
    $("resolutionStatus").textContent = `${width} × ${height}`;
    displayRatio = width / height;
    if (resized) fitScreen();
}
function stopVideo(s) {
    s.video?.abort.abort();
    if (s.video?.decoder?.state !== "closed") s.video?.decoder?.close();
    if (s.video) s.video.metadata.clear();
    s.video = null;
}
function stopAudio(s) {
    const audio = s.audio;
    s.audio = null;
    if (audio) {
        audio.abort.abort();
        if (audio.decoder?.state !== "closed") audio.decoder?.close();
        audio.sources.forEach(source => { try { source.stop(); } catch {} source.disconnect(); });
        void audio.context.close();
    }
    $("sound").textContent = "开启声音";
    $("sound").setAttribute("aria-pressed", "false");
}
function disconnect(text = "已断开。") {
    pointer = null;
    feedback("");
    const s = session;
    session = null;
    if (s) {
        s.abort.abort();
        stopVideo(s);
        stopAudio(s);
        clearInterval(s.watchdog);
        clearPicture(s);
        s.token = "";
    }
    $("connect").disabled = false;
    $("connectForm").hidden = shared;
    $("credentialHint").hidden = shared;
    $("reconnect").hidden = !shared;
    $("reconnect").disabled = !validAccess(access);
    $("room").disabled = false;
    $("token").disabled = false;
    $("token").value = "";
    for (const id of ["refresh", "disconnect", "sound"]) $(id).disabled = true;
    setStatus(text);
    $("audioStatus").textContent = "";
    renderMetrics();
}
async function snapshot(s) {
    if (s.snapshotBusy || !current(s)) return;
    const modeEpoch = s.modeEpoch;
    s.snapshotBusy = true;
    $("refresh").disabled = true;
    clearPicture(s);
    try {
        const response = await request(s, "/screen/latest.jpg");
        const meta = JSON.parse(response.headers.get("X-Frame-Metadata"));
        if (meta?.instanceId !== s.instanceId || !meta.frameId || !meta.screenEpoch) throw new Error("截图引用无效，请重新连接");
        const blob = await response.blob();
        if (current(s) && s.modeEpoch === modeEpoch) received(s, blob.size);
        const image = await createImageBitmap(blob);
        try { if (current(s) && s.modeEpoch === modeEpoch) showPicture(s, image, meta); }
        finally { image.close(); }
        if (current(s) && s.modeEpoch === modeEpoch) setStatus("截图已更新 · 点击画面可操作");
    } catch (error) {
        if (current(s) && s.modeEpoch === modeEpoch) setStatus(error.message, true);
    } finally {
        s.snapshotBusy = false;
        if (current(s)) $("refresh").disabled = $("mode").value !== "snapshot";
    }
}
async function video(s) {
    const v = { abort: new AbortController(), decoder: null, metadata: new Map(), generation: null, waitingKey: true };
    s.video = v;
    const active = () => current(s) && s.video === v;
    const fail = (error) => {
        if (!active()) return;
        stopVideo(s);
        clearPicture(s);
        setStatus(`视频已停止：${error.message}。可切换截图或重新连接。`, true);
    };
    try {
        const response = await request(s, "/screen/video", {}, v.abort.signal);
        await readRecords(response.body, 256 * 1024, async (packet) => {
            if (!active()) return;
            received(s, packet.byteLength + 4);
            const { meta, timestamp, data } = mediaPacket(packet, s.instanceId, "frame");
            if (!/^avc1\.[0-9a-f]{6}$/i.test(meta.codec) || !meta.screenEpoch ||
                !Number.isInteger(meta.width) || !Number.isInteger(meta.height) ||
                meta.width <= 0 || meta.height <= 0 || meta.width > 8192 || meta.height > 8192 ||
                typeof meta.keyFrame !== "boolean") throw new Error("视频参数无效");
            const generation = JSON.stringify([meta.generation, meta.screenEpoch, meta.codec, meta.width, meta.height]);
            if (v.generation !== generation) {
                if (v.decoder?.state !== "closed") v.decoder?.close();
                v.metadata.clear();
                v.generation = generation;
                v.waitingKey = true;
                clearPicture(s);
                const config = { codec: meta.codec, codedWidth: meta.width, codedHeight: meta.height, optimizeForLatency: true };
                const support = await VideoDecoder.isConfigSupported(config);
                if (!active()) return;
                if (!support.supported) throw new Error("浏览器不支持该 H.264 格式");
                const decoder = new VideoDecoder({
                    error: fail,
                    output(frame) {
                        try {
                            const m = v.metadata.get(frame.timestamp);
                            v.metadata.delete(frame.timestamp);
                            if (active() && v.decoder === decoder && m && performance.now() - m.receivedAt < 1000) {
                                showPicture(s, frame, m);
                                setStatus("视频已连接 · 通过 Hub 中继 · 点击画面可操作");
                            }
                        } finally { frame.close(); }
                    },
                });
                v.decoder = decoder;
                decoder.configure(config);
            }
            if (v.decoder.decodeQueueSize >= 24 || v.metadata.size >= 32) throw new Error("浏览器解码积压");
            if (v.waitingKey && !meta.keyFrame) return;
            v.waitingKey = false;
            v.metadata.set(timestamp, { ...meta, receivedAt: performance.now() });
            v.decoder.decode(new EncodedVideoChunk({ type: meta.keyFrame ? "key" : "delta", timestamp, data }));
        });
        fail(new Error("媒体连接结束"));
    } catch (error) { fail(error); }
}
async function setMode(s) {
    s.modeEpoch = (s.modeEpoch || 0) + 1;
    stopVideo(s);
    clearPicture(s);
    resetMetrics(s);
    $("refresh").disabled = $("mode").value !== "snapshot";
    feedback("");
    s.lastFrame = performance.now();
    setStatus($("mode").value === "snapshot" ? "正在获取截图…" : "正在接收中继视频…");
    if ($("mode").value === "snapshot") await snapshot(s);
    else if (!s.capabilities.videoSupported) setStatus("设备未声明视频能力，请切换截图。", true);
    else {
        void video(s);
    }
}
async function connect({ token, room }) {
    if (location.protocol !== "https:") { setStatus("请使用 Hub 的 HTTPS 地址连接。", true); return; }
    disconnect();
    if (!validAccess({ token, room })) {
        setStatus("控制链接不完整或格式无效，请向提供者获取完整链接。", true);
        return;
    }
    const s = { token, base: `/api/v1/remote-control/rooms/${encodeURIComponent(room)}`,
        abort: new AbortController(), picture: null, actionBusy: false };
    session = s;
    resetMetrics(s);
    $("roomLabel").textContent = room;
    $("connect").disabled = true;
    $("room").disabled = true;
    $("token").disabled = true;
    $("disconnect").disabled = false;
    $("reconnect").hidden = true;
    setStatus("正在检查房间…");
    try {
        const capabilities = await (await request(s, "/status")).json();
        if (!current(s)) return;
        if (!capabilities.connected) throw new Error(errors.device_offline);
        s.capabilities = capabilities;
        s.instanceId = capabilities.instanceId;
        $("connectForm").hidden = true;
        $("credentialHint").hidden = true;
        panel.close();
        $("sound").disabled = !capabilities.audioSupported || typeof AudioDecoder !== "function" || typeof AudioContext !== "function";
        $("audioStatus").textContent = capabilities.audioSupported ? "声音可按需开启。" : "这台手机未提供播放音频（MI6 / Android 9 不支持）。";
        s.watchdog = setInterval(() => {
            if (s.video && performance.now() - s.lastFrame > 6000) {
                stopVideo(s); clearPicture(s);
                setStatus("超过 6 秒没有新画面，请重新连接或切换截图。", true);
            }
        }, 1000);
        if (!capabilities.videoSupported) $("mode").value = "snapshot";
        await setMode(s);
    } catch (error) { if (current(s)) disconnect(error.message); }
}
$("connectForm").addEventListener("submit", event => {
    event.preventDefault();
    void connect({ token: $("token").value.trim(), room: $("room").value.trim() });
});
$("reconnect").addEventListener("click", () => { if (shared) void connect(access); });
$("mode").addEventListener("change", () => {
    $("modeSummary").textContent = `中继 · ${$("mode").value === "video" ? "视频" : "截图"}`;
    if (session?.capabilities) void setMode(session);
});
$("refresh").addEventListener("click", () => { if (session) void snapshot(session); });
$("disconnect").addEventListener("click", () => disconnect());

// Ignore drags: the relay currently supports a single tap, not swipe gestures.
canvas.addEventListener("pointerdown", e => {
    pointer = e.isPrimary && e.button === 0 && !panel.open
        ? { id: e.pointerId, x: e.clientX, y: e.clientY, at: performance.now() } : null;
    if (pointer) canvas.setPointerCapture(e.pointerId);
});
canvas.addEventListener("pointermove", e => {
    if (pointer && Math.hypot(pointer.x - e.clientX, pointer.y - e.clientY) > 10) pointer = null;
});
canvas.addEventListener("pointercancel", () => { pointer = null; });
canvas.addEventListener("lostpointercapture", () => { pointer = null; });
canvas.addEventListener("pointerup", async e => {
    const start = pointer; pointer = null;
    if (!start || start.id !== e.pointerId || Math.hypot(start.x - e.clientX, start.y - e.clientY) > 10 ||
        performance.now() - start.at > 700) return;
    const s = session, picture = s?.picture, displayedPoint = tapPoint(canvas.getBoundingClientRect(), e.clientX, e.clientY);
    const point = displayedPoint && (viewRotation === 90 ? { x: displayedPoint.y, y: 1 - displayedPoint.x } : displayedPoint);
    if (!s || !picture || !point || s.actionBusy || panel.open) return;
    if (performance.now() - picture.drawnAt > 5000) { feedback("画面已过期，请先刷新再点击。", true); return; }
    s.actionBusy = true;
    feedback("正在发送点击…");
    try {
        const body = { requestId: crypto.randomUUID(), instanceId: picture.instanceId, point,
            ...(picture.frameId ? { frameId: picture.frameId } : { screenEpoch: picture.screenEpoch }) };
        const result = await (await request(s, "/actions/tap", { method: "POST",
            headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })).json();
        if (!current(s)) return;
        feedback(result.status === "completed" ? "点击已完成" : "点击已受理，请确认画面。");
        if ($("mode").value === "snapshot" && !s.snapshotBusy) await snapshot(s);
    } catch (error) {
        if (current(s)) feedback(`${error.message}（未自动重发点击）`, true);
    } finally { s.actionBusy = false; }
});
$("sound").addEventListener("click", async () => {
    const s = session;
    if (!s) return;
    if (s.audio) { stopAudio(s); $("audioStatus").textContent = "已静音。"; return; }
    const a = { abort: new AbortController(), context: new AudioContext({ latencyHint: "interactive", sampleRate: 48000 }),
        sources: new Set(), decoder: null, nextTime: 0 };
    s.audio = a;
    const active = () => current(s) && s.audio === a;
    const fail = (error) => { if (active()) { stopAudio(s); $("audioStatus").textContent = `声音已停止：${error.message}`; } };
    $("sound").textContent = "静音";
    $("sound").setAttribute("aria-pressed", "true");
    try {
        await a.context.resume();
        if (!active()) return;
        a.decoder = new AudioDecoder({
            error: fail,
            output(data) {
                try {
                    if (!active() || a.sources.size >= 16) return;
                    const now = a.context.currentTime;
                    if (a.nextTime - now > .25) return;
                    const buffer = a.context.createBuffer(data.numberOfChannels, data.numberOfFrames, data.sampleRate);
                    for (let channel = 0; channel < data.numberOfChannels; channel++) data.copyTo(buffer.getChannelData(channel), { planeIndex: channel, format: "f32-planar" });
                    const source = a.context.createBufferSource();
                    source.buffer = buffer; source.connect(a.context.destination); a.sources.add(source);
                    source.onended = () => { a.sources.delete(source); source.disconnect(); };
                    const start = Math.max(now + .02, a.nextTime);
                    source.start(start); a.nextTime = start + buffer.duration;
                    $("audioStatus").textContent = "正在播放手机声音";
                } catch (error) { fail(error); }
                finally { data.close(); }
            },
        });
        a.decoder.configure({ codec: "opus", sampleRate: 48000, numberOfChannels: 2 });
        const response = await request(s, "/screen/audio", {}, a.abort.signal);
        await readRecords(response.body, 16 * 1024, packet => {
            if (!active()) return;
            received(s, packet.byteLength + 4);
            const { meta, timestamp, data } = mediaPacket(packet, s.instanceId, "audio");
            if (meta.codec !== "opus" || meta.sampleRate !== 48000 || meta.channels !== 2) throw new Error("声音参数无效");
            if (a.decoder.decodeQueueSize < 8) a.decoder.decode(new EncodedAudioChunk({ type: "key", timestamp, data }));
        });
        fail(new Error("音频连接结束"));
    } catch (error) { fail(error); }
});
$("connection").addEventListener("click", () => openPanel("status", $("connection")));
$("openPanel").addEventListener("click", () => openPanel("settings", $("openPanel")));
$("closePanel").addEventListener("click", () => panel.close());
panel.addEventListener("close", () => {
    pointer = null;
    const target = focusMode ? $("restoreControls") : panelTrigger ?? $("openPanel");
    target.focus();
    fitScreen();
});
panel.addEventListener("click", e => {
    const bounds = panel.getBoundingClientRect();
    if (e.target === panel && (e.clientX < bounds.left || e.clientX > bounds.right ||
        e.clientY < bounds.top || e.clientY > bounds.bottom)) panel.close();
});
const tabs = [...document.querySelectorAll("[data-panel-tab]")];
for (const tab of tabs) {
    tab.addEventListener("click", () => selectTab(tab.dataset.panelTab));
    tab.addEventListener("keydown", e => {
        const index = tabs.indexOf(tab);
        const next = e.key === "ArrowRight" ? (index + 1) % tabs.length
            : e.key === "ArrowLeft" ? (index + tabs.length - 1) % tabs.length
            : e.key === "Home" ? 0 : e.key === "End" ? tabs.length - 1 : null;
        if (next !== null) { e.preventDefault(); selectTab(tabs[next].dataset.panelTab); }
    });
}
$("focusMode").addEventListener("click", () => { setFocusMode(true); fitScreen(); });
$("restoreControls").addEventListener("click", () => { setFocusMode(false); fitScreen(); });
$("browserFullscreen").disabled = !document.fullscreenEnabled;
$("fullscreenHint").textContent = document.fullscreenEnabled ? "" : "当前浏览器不支持全屏，可使用专注模式。";
$("browserFullscreen").addEventListener("click", async () => {
    pointer = null;
    try {
        await document.documentElement.requestFullscreen();
        panel.close();
        setFocusMode(true);
        updateViewport();
    } catch { $("fullscreenHint").textContent = "浏览器未能进入全屏，可使用专注模式。"; }
});
document.addEventListener("fullscreenchange", () => {
    if (!document.fullscreenElement && focusMode) setFocusMode(false);
    updateViewport();
});
addEventListener("resize", updateViewport);
visualViewport?.addEventListener("resize", updateViewport);
viewportOrientation.addEventListener("change", updateViewport);
new ResizeObserver(fitScreen).observe($("screenStage"));
setInterval(renderMetrics, 500);
updateViewport();
addEventListener("pagehide", () => disconnect());
// Opening another token link in this tab is a same-document navigation.
// Reload to release the old session and authenticate the new link.
addEventListener("hashchange", () => location.reload());
document.addEventListener("visibilitychange", () => { if (document.hidden && session) disconnect("页面已进入后台，连接已释放；回来后请重新连接。"); });
if (shared) void connect(access);
else openPanel("settings", $("openPanel"));
