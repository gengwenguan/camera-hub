import { readRecords, mediaPacket, tapPoint, VideoLatency } from "./phone-stream.js";

const $ = (id) => document.getElementById(id);
const canvas = $("screen"), ctx = canvas.getContext("2d", { alpha: false });
const mediaTransport = $("mediaTransport");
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
const supportedMoq = isSecureContext && typeof WebTransport === "function";
const MOVE_THRESHOLD = 10, LONG_PRESS_MS = 500;
if (!supportedVideo) {
    $("mode").value = "snapshot";
    $("mode").options[0].disabled = true;
}

let lastStatusKey = "";
function setStatus(text, problem = false) {
    const key = [
        text,
        problem,
        Boolean(session),
        Boolean(session?.picture),
        session?.picture?.controllable === false,
        $("mode").value,
    ].join("|");
    if (lastStatusKey === key) return;
    lastStatusKey = key;
    if ($("status").textContent !== text) $("status").textContent = text;
    if ($("empty").textContent !== text) $("empty").textContent = text;
    const noticeText = problem && session?.picture ? text : "";
    if ($("notice").textContent !== noticeText) $("notice").textContent = noticeText;
    const ready = String(Boolean(session?.picture));
    if ($("connection").dataset.ready !== ready) $("connection").dataset.ready = ready;
    const connectionText = !session ? "未连接" : session.picture?.controllable === false ? "观看中" :
        session.picture ? "可控制" : problem ? "等待画面" : "连接中";
    if ($("connectionText").textContent !== connectionText) $("connectionText").textContent = connectionText;
    const modeSummary = `中继 · ${$("mode").value === "video" ? "视频" : "截图"}`;
    if ($("modeSummary").textContent !== modeSummary) $("modeSummary").textContent = modeSummary;
}
function feedback(text, error = false) {
    clearTimeout(feedbackTimer);
    $("action").textContent = text;
    $("action").dataset.error = String(error);
    if (text) feedbackTimer = setTimeout(() => { $("action").textContent = ""; }, error ? 6000 : 2000);
}
function updateActions() {
    const s = session;
    for (const button of document.querySelectorAll("[data-global-action]")) {
        button.disabled = !s?.capabilities?.globalActionsSupported || s.actionBusy;
        button.title = !s?.capabilities ? "等待手机连接" : !s.capabilities.globalActionsSupported
            ? "请升级手机 App 以支持此操作" : s.actionBusy ? "正在执行动作" : "";
    }
    $("gestureHint").textContent = s?.drag?.ready() && $("mode").value === "video"
        ? "可点击、长按或持续拖动，松手时释放。"
        : s?.capabilities && !s.capabilities.swipeSupported
        ? "当前手机仅支持点击，请升级手机 App 后使用滑动。"
        : "可点击或滑动；按住不动后松手，可在手机上执行长按。";
}
const FLOAT_POS_STORAGE_KEY = "phone-control-float-pos";
const INTERCEPT_BACK_STORAGE_KEY = "phone-control-intercept-back";
let interceptBack = true;
try { interceptBack = localStorage.getItem(INTERCEPT_BACK_STORAGE_KEY) !== "false"; } catch (_) {}
let backGuardActive = false;
let releasingBackGuard = false;
let floatMenuOpen = false;
let floatCollapseTimer = 0;
let floatPos = { side: "right", yRatio: 0.72 };
try {
    const saved = JSON.parse(localStorage.getItem(FLOAT_POS_STORAGE_KEY) || "null");
    if (saved && (saved.side === "left" || saved.side === "right") && Number.isFinite(saved.yRatio)) {
        floatPos = { side: saved.side, yRatio: Math.max(0.08, Math.min(0.92, saved.yRatio)) };
    }
} catch (_) {}

function applyFloatPos() {
    const nav = $("floatNav");
    if (!nav) return;
    const vh = visualViewport?.height ?? innerHeight;
    const y = Math.max(16, Math.min(vh - 64, vh * floatPos.yRatio));
    nav.dataset.side = floatPos.side;
    nav.style.top = `${y}px`;
    nav.style.bottom = "auto";
    if (floatPos.side === "left") {
        nav.style.left = "max(10px, var(--safe-left))";
        nav.style.right = "auto";
    } else {
        nav.style.right = "max(10px, var(--safe-right))";
        nav.style.left = "auto";
    }
}

function setFloatMenuOpen(open) {
    floatMenuOpen = open;
    clearTimeout(floatCollapseTimer);
    const nav = $("floatNav");
    const menu = $("floatNavMenu");
    const toggle = $("floatNavToggle");
    if (!nav || !menu || !toggle) return;
    nav.dataset.open = String(open);
    menu.hidden = !open;
    toggle.setAttribute("aria-expanded", String(open));
    if (open) {
        floatCollapseTimer = setTimeout(() => setFloatMenuOpen(false), 4500);
    }
}

function syncBackGuard() {
    const want = interceptBack && focusMode;
    if (want && !backGuardActive) {
        try {
            history.pushState({ remoteBackGuard: true }, "", location.href);
            backGuardActive = true;
        } catch (_) {}
    } else if (!want && backGuardActive) {
        backGuardActive = false;
        if (history.state?.remoteBackGuard) {
            releasingBackGuard = true;
            history.back();
        }
    }
}

function setFocusMode(enabled, automatic = false) {
    cancelPointer();
    focusMode = enabled;
    orientationFocus = enabled && automatic;
    document.body.classList.toggle("focus-mode", enabled);
    if ($("floatNav")) {
        $("floatNav").hidden = !enabled;
        setFloatMenuOpen(false);
        if (enabled) applyFloatPos();
    }
    syncBackGuard();
    if (!enabled && document.fullscreenElement) void document.exitFullscreen().catch(() => {});
    if (!automatic) (enabled ? $("floatNavToggle") : $("focusMode"))?.focus();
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
        cancelPointer();
        viewRotation = rotation;
        document.body.classList.toggle("rotated-view", rotation === 90);
    }
    const bounds = $("screenStage").getBoundingClientRect();
    const width = Math.min(rotation ? bounds.height : bounds.width, (rotation ? bounds.width : bounds.height) * ratio);
    $("screenShell").style.width = `${width}px`;
    $("screenShell").style.height = `${width / ratio}px`;
}
function updateViewport() {
    cancelPointer();
    document.documentElement.style.setProperty("--viewport-height", `${visualViewport?.height ?? innerHeight}px`);
    document.documentElement.style.setProperty("--viewport-width", `${visualViewport?.width ?? innerWidth}px`);
    fitScreen();
    applyFloatPos();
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
    cancelPointer();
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
    const latency = s?.video?.latency?.read(now);
    const value = latency ? `约 ${latency.ms} ms` : "—";
    $("liveLatency").textContent = value;
    $("latencyStatus").textContent = latency ? `${value} · 校时误差约 ±${latency.error} ms`
        : !s?.capabilities ? "—" : $("mode").value !== "video" ? "仅视频模式测量"
        : !s.capabilities.videoClockSupported ? "当前设备不支持" : "暂无有效测量";
    if (s?.video) void probeVideoClock(s, s.video, now);
    if (s?.drag && s.dragReady !== s.drag.ready()) {
        s.dragReady = s.drag.ready();
        updateActions();
    }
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
    action_not_supported: "当前手机未提供此操作，请升级手机 App 后重新连接。",
    action_outcome_unknown: "操作结果未知，请先查看画面再决定是否再次操作。",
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

const MOQ_MEDIA_MS = 5000;
const MOQ_PLAY_STALL_MS = 10000;
const MOQ_STALL_KEY_MS = 3000;
const MOQ_PATH = "/api/v1/remote-control/media/moq";

function stopMoq(s) {
    s.moq?.abort.abort();
    s.moq = null;
    s.catalog = null;
    if (current(s)) updateMediaSources(s);
}
function wantsMoq(s) {
    if (!supportedMoq || !s.capabilities?.mediaMoqSupported || mediaTransport.value === "https") return false;
    return mediaTransport.value !== "auto" || (supportedVideo && s.capabilities.mediaDatagramSupported);
}
function updateMediaSources(s) {
    const tracks = s.catalog?.tracks ?? [];
    for (const kind of ["video", "audio"]) {
        const choices = new Map();
        for (const track of tracks) if (track.kind === kind) choices.set(track.sourceId, track.primary);
        const select = $(`${kind}Source`);
        const wanted = s.source[kind];
        const missing = s.catalog && wanted && !choices.has(wanted);
        select.parentElement.hidden = choices.size <= 1 && !missing;
        select.replaceChildren(new Option("自动", ""), ...[...choices].sort(([a, ap], [b, bp]) =>
            Number(bp) - Number(ap) || a.localeCompare(b)).map(([id, primary]) =>
            new Option(primary ? (kind === "video" ? "主画面" : "主音频") : id, id)));
        if (missing) select.add(new Option(`${wanted}（暂不可用）`, wanted));
        select.value = wanted ?? "";
    }
    const hasAudio = s.catalog ? tracks.some(track => track.kind === "audio") : s.capabilities.audioSupported;
    $("sound").disabled = $("quickSound").disabled = (!s.audio && !hasAudio) || typeof AudioDecoder !== "function" ||
        typeof AudioContext !== "function";
    if (!s.audio) $("audioStatus").textContent = hasAudio ? "声音可按需开启。" :
        wantsMoq(s) && s.moq && !s.catalog ? "正在读取媒体目录…" : "当前没有可播放的音频。";
}
function getMoq(s) {
    if (!s.moq) {
        const abort = new AbortController();
        const initial = setTimeout(() => { if (s.moq?.abort === abort) stopMoq(s); }, MOQ_MEDIA_MS);
        abort.signal.addEventListener("abort", () => clearTimeout(initial), {once: true});
        const promise = (async () => {
            const module = await import("/generated/relay-moq.js");
            const ticket = await (await request(s, "/media/ticket", { method: "POST" }, abort.signal)).json();
            if (ticket.instanceId !== s.instanceId || ticket.path !== MOQ_PATH || ticket.namespace !== "room-media" ||
                ticket.catalogTrack !== "catalog" ||
                !Number.isInteger(ticket.port) || ticket.port < 1 || ticket.port > 65535 ||
                typeof ticket.ticket !== "string" || !/^[0-9a-f]{64}$/.test(ticket.ticket)) {
                throw new Error("MoQ 观看凭据无效");
            }
            const url = new URL(location.origin);
            url.port = String(ticket.port);
            url.pathname = ticket.path;
            let lastKey = -Infinity;
            const requestKey = () => {
                if (performance.now() - lastKey < 150) return;
                lastKey = performance.now();
                void request(s, "/media/keyframe", {method:"POST"}, abort.signal).catch(() => {});
            };
            const viewer = await module.open({ url, namespace: ticket.namespace, catalogTrack: ticket.catalogTrack,
                ticket: ticket.ticket, signal: abort.signal, requestKey });
            abort.signal.throwIfAborted();
            const closed = () => {
                if (s.moq?.abort === abort && !abort.signal.aborted) stopMoq(s);
            };
            viewer.closed.addEventListener("abort", closed, {once: true});
            if (viewer.closed.aborted) closed();
            viewer.observe(snapshot => {
                if (!current(s) || s.moq?.abort !== abort) return;
                clearTimeout(initial);
                s.catalog = snapshot;
                updateMediaSources(s);
            });
            return viewer;
        })();
        s.moq = { abort, promise };
        void promise.catch(() => { if (s.moq?.abort === abort) stopMoq(s); });
    }
    return s.moq.promise;
}

async function startDragTransport(s) {
    if (!supportedMoq || !s.capabilities.dragDatagramSupported || s.dragAttempt ||
        $("mode").value !== "video") return;
    const attempt = new AbortController();
    s.dragAttempt = attempt;
    const signal = AbortSignal.any([attempt.signal, s.abort.signal]);
    const timer = setTimeout(() => attempt.abort(), MOQ_MEDIA_MS);
    try {
        const module = await import("/generated/relay-moq.js");
        const ticket = await (await request(s, "/control/ticket", {method:"POST"}, signal)).json();
        const path = "/api/v1/remote-control/control/moq";
        if (ticket.instanceId !== s.instanceId || ticket.path !== path || ticket.namespace !== "room-control" ||
            !Number.isInteger(ticket.port) || ticket.port < 1 || ticket.port > 65535 ||
            typeof ticket.ticket !== "string" || !/^[0-9a-f]{64}$/.test(ticket.ticket)) return;
        const url = new URL(location.origin);
        url.port = String(ticket.port);
        url.pathname = path;
        const drag = await module.openDrag({url, ticket:ticket.ticket, namespace:ticket.namespace, signal});
        if (!current(s) || signal.aborted) { drag.close(); return; }
        clearTimeout(timer);
        s.drag = drag;
        updateActions();
        await drag.done;
        if (current(s)) {
            if (pointer?.drag === drag) {
                cancelPointer();
                feedback("拖动连接已断开，请松手后重试。", true);
            }
            s.drag = null;
            updateActions();
        }
    } catch {
        // The ordinary swipe remains available independently of WebTransport.
    } finally {
        clearTimeout(timer);
        attempt.abort();
        // Leave this attempt recorded until a page reconnect.
    }
}
async function untilAbort(task, signal) {
    signal.throwIfAborted();
    let listener;
    const stopped = new Promise((_, reject) => {
        listener = () => reject(signal.reason);
        signal.addEventListener("abort", listener, { once: true });
    });
    try { return await Promise.race([task, stopped]); }
    finally { signal.removeEventListener("abort", listener); }
}
async function readMedia(s, media, kind, accept, gap, fallback, onTrack) {
    const signal = media.abort.signal, indicator = $(`${kind}TransportStatus`);
    signal.throwIfAborted();
    const tryMoq = wantsMoq(s);
    let backedOff = false;
    let primary = true;
    if (tryMoq) {
        const automatic = mediaTransport.value === "auto";
        media.autoMoq = automatic;
        const attempt = new AbortController();
        const cancel = () => attempt.abort();
        const stop = () => {
            clearTimeout(timer);
            clearTimeout(keyTimer);
            timer = undefined;
            keyTimer = undefined;
        };
        const arm = () => {
            stop();
            const timeout = waitingForPicture ? MOQ_MEDIA_MS : MOQ_PLAY_STALL_MS;
            timer = setTimeout(cancel, timeout);
            if (!waitingForPicture && kind === "video") {
                keyTimer = setTimeout(() => {
                    if (!attempt.signal.aborted && primary) {
                        void request(s, "/media/keyframe", { method: "POST" }, attempt.signal).catch(() => {});
                    }
                }, MOQ_STALL_KEY_MS);
            }
        };
        let timer, keyTimer;
        let waitingForPicture = automatic && kind === "video";
        if (waitingForPicture) media.pictureReady = () => {
            waitingForPicture = false;
            media.pictureReady = null;
            arm();
        };
        signal.addEventListener("abort", cancel, { once: true });
        media.failMoq = cancel;
        media.transport = "moq";
        indicator.textContent = "正在连接 MoQ…";
        arm();
        try {
            const viewer = await untilAbort(getMoq(s), attempt.signal);
            await untilAbort(viewer.read(kind, attempt.signal, async (packet, track) => {
                attempt.signal.throwIfAborted();
                if (!waitingForPicture) arm();
                indicator.textContent = track.transport === "datagram" ? "MoQ Datagram" : "MoQ";
                await accept(packet, packet.byteLength);
            }, gap, {
                selection: {
                    preference: () => mediaTransport.value === "moq" ? "stream" : "datagram",
                    source: kind => s.source[kind],
                    events: s.mediaSelection,
                },
                onTrack(track) {
                    if (attempt.signal.aborted) return;
                    if (track) {
                        primary = track.primary;
                        if (automatic && primary && track.transport !== "datagram") {
                            cancel();
                            return;
                        }
                        if (waitingForPicture || timer === undefined) arm();
                    } else if (!automatic || s.source[kind]) stop();
                    indicator.textContent = track ? "正在订阅 MoQ…" : "等待媒体来源…";
                    onTrack(track);
                },
            }), attempt.signal);
            throw new Error("MoQ 媒体已结束");
        } catch (error) {
            if (signal.aborted) return;
            if (!primary) throw error;
            backedOff = true;
        } finally {
            stop();
            cancel();
            signal.removeEventListener("abort", cancel);
            media.transport = null;
            media.failMoq = null;
            media.pictureReady = null;
        }
        if (signal.aborted) return;
        if (automatic && s.video?.transport !== "moq" && s.audio?.transport !== "moq") stopMoq(s);
        fallback();
    }
    onTrack({primary:true});
    media.transport = "https";
    indicator.textContent = backedOff ? "HTTPS（已从 MoQ 回退）" : "HTTPS";
    const response = await request(s, `/screen/${kind}`, {}, signal);
    await readRecords(response.body, kind === "video" ? 256 * 1024 : 16 * 1024,
        packet => accept(packet, packet.byteLength + 4));
}

function current(s) { return session === s && !s.abort.signal.aborted; }
async function probeVideoClock(s, v, now) {
    if (!v.latency || !s.picture || s.picture.controllable === false || document.hidden || s.actionBusy || pointer ||
        now - s.lastFrame > 1000 || v.clockProbe || now < v.nextClockAt) return;
    v.nextClockAt = now + 5000;
    const controller = new AbortController();
    v.clockProbe = controller;
    const timeout = setTimeout(() => controller.abort(), 1500);
    try {
        const start = performance.now();
        const response = await request(s, "/clock", { method: "POST" }, controller.signal);
        const reply = await response.json(), end = performance.now();
        if (current(s) && s.video === v && !document.hidden && !controller.signal.aborted) {
            v.latency.calibrate(reply, s.instanceId, start, end);
        }
    } catch {
        // A skipped or failed probe must not change the viewer connection.
    } finally {
        clearTimeout(timeout);
        v.clockProbe = null;
    }
}

function cancelPointer() {
    const previous = pointer;
    pointer = null;
    cancelAnimationFrame(previous?.moveRaf);
    previous?.drag?.end();
}
function invalidatePicture(s, keepDrag = false) {
    if (!keepDrag || !pointer?.drag) cancelPointer();
    s.picture = null;
}
function clearPicture(s) {
    invalidatePicture(s);
    lastStatusKey = "";
    s.video?.latency?.clearFrames();
    $("liveLatency").textContent = "—";
    canvas.hidden = true;
    if ($("emptyBox")) $("emptyBox").hidden = false;
    $("empty").hidden = false;
    $("liveMetrics").hidden = true;
    $("connection").dataset.ready = "false";
    $("resolutionStatus").textContent = "—";
}
function showPicture(s, image, meta, videoLatency) {
    if (!current(s)) return;
    const width = image.displayWidth || image.width, height = image.displayHeight || image.height;
    const resized = canvas.width !== width || canvas.height !== height;
    if (resized) { cancelPointer(); canvas.width = width; canvas.height = height; }
    ctx.drawImage(image, 0, 0, width, height);
    const now = performance.now();
    s.picture = { ...meta, drawnAt: now };
    s.lastFrame = now;
    videoLatency?.draw(now, image.timestamp);
    s.draws.push(s.lastFrame);
    s.draws = s.draws.filter(at => s.lastFrame - at <= 3000);
    if (canvas.hidden) canvas.hidden = false;
    if ($("emptyBox") && !$("emptyBox").hidden) $("emptyBox").hidden = true;
    if (!$("empty").hidden) $("empty").hidden = true;
    if ($("liveMetrics").hidden) $("liveMetrics").hidden = false;
    const resolutionText = `${width} × ${height}`;
    if (resized || $("resolutionStatus").textContent !== resolutionText) {
        $("resolutionStatus").textContent = resolutionText;
    }
    displayRatio = width / height;
    if (resized) fitScreen();
}
function stopVideo(s) {
    s.video?.abort.abort();
    s.video?.clockProbe?.abort();
    if (s.video?.animation) {
        cancelAnimationFrame(s.video.animation);
        s.video.animation = 0;
    }
    s.video?.latest?.frame.close();
    if (s.video) s.video.latest = null;
    if (s.video?.decoder?.state !== "closed") s.video?.decoder?.close();
    if (s.video) s.video.metadata.clear();
    s.video = null;
    $("videoTransportStatus").textContent = "—";
}
function setAudioPlaying(playing) {
    for (const id of ["sound", "quickSound"]) {
        $(id).textContent = playing ? "静音" : "开启声音";
        $(id).setAttribute("aria-pressed", String(playing));
    }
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
    setAudioPlaying(false);
    $("audioTransportStatus").textContent = "—";
    if (current(s) && s.capabilities) updateMediaSources(s);
}
function disconnect(text = "已断开。", clearTokens = true) {
    cancelPointer();
    feedback("");
    const s = session;
    session = null;
    updateActions();
    if (s) {
        s.abort.abort();
        stopMoq(s);
        stopVideo(s);
        stopAudio(s);
        clearInterval(s.watchdog);
        clearPicture(s);
        s.token = "";
    }
    $("connect").disabled = false;
    $("connectForm").hidden = shared;
    $("credentialHint").hidden = shared;
    const canRetry = validAccess(access) || (/^[A-Za-z0-9_\-]{1,64}$/.test($("room").value.trim()) && /^[A-Fa-f0-9]{64}$/.test($("token").value.trim()));
    $("reconnect").hidden = !canRetry;
    $("reconnect").disabled = !canRetry;
    $("emptyActions").hidden = !canRetry;
    $("emptyReconnect").disabled = !canRetry;
    $("room").disabled = false;
    $("token").disabled = false;
    if (clearTokens) $("token").value = "";
    $("copyAiAccess").disabled = !(shared && validAccess(access));
    for (const id of ["disconnect", "sound", "quickSound"]) $(id).disabled = true;
    updateSnapshotButtons(null);
    for (const kind of ["video", "audio"]) $(`${kind}Source`).parentElement.hidden = true;
    setStatus(text);
    $("audioStatus").textContent = "";
    renderMetrics();
}
function updateSnapshotButtons(s) {
    const visible = Boolean(s?.capabilities) && $("mode").value === "snapshot";
    $("quickRefresh").hidden = !visible;
    $("refresh").disabled = $("quickRefresh").disabled = !visible || s.snapshotBusy === s.modeEpoch;
}
async function snapshot(s) {
    if (!current(s) || s.snapshotBusy === s.modeEpoch) return;
    const modeEpoch = s.modeEpoch;
    s.snapshotBusy = modeEpoch;
    updateSnapshotButtons(s);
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
        if (current(s) && s.snapshotBusy === modeEpoch) {
            s.snapshotBusy = null;
            updateSnapshotButtons(s);
        }
    }
}
async function video(s) {
    const v = { abort: new AbortController(), decoder: null, metadata: new Map(), generation: null,
        primary: true, waitingCatalog: false, latest: null, animation: 0,
        latency: s.capabilities.videoClockSupported ? new VideoLatency() : null, nextClockAt: 0, clockProbe: null };
    s.video = v;
    const active = () => current(s) && s.video === v;
    const clearPendingFrame = () => {
        if (v.animation) {
            cancelAnimationFrame(v.animation);
            v.animation = 0;
        }
        v.latest?.frame.close();
        v.latest = null;
    };
    const drawPending = () => {
        v.animation = 0;
        const pending = v.latest;
        v.latest = null;
        if (!pending) return;
        try {
            if (!active() || document.hidden) return;
            showPicture(s, pending.frame, pending.meta, pending.latency);
            v.pictureReady?.();
            setStatus(pending.primary ? "视频已连接 · 通过 Hub 中继 · 点击画面可操作" :
                "视频已连接 · 此来源仅供观看");
        } finally {
            pending.frame.close();
        }
    };
    const fail = (error) => {
        if (!active()) return;
        stopVideo(s);
        clearPicture(s);
        setStatus(`视频已停止：${error.message}。可切换截图或重新连接。`, true);
    };
    const resetDecoder = () => {
        clearPendingFrame();
        if (v.decoder?.state !== "closed") v.decoder?.close();
        v.decoder = null;
        v.metadata.clear();
    };
    try {
        await readMedia(s, v, "video", async (packet, bytes) => {
            if (!active()) return;
            received(s, bytes);
            const { meta, timestamp, data } = mediaPacket(packet, s.instanceId, "frame");
            if (!/^avc1\.[0-9a-f]{6}$/i.test(meta.codec) || !meta.screenEpoch ||
                !Number.isInteger(meta.width) || !Number.isInteger(meta.height) ||
                meta.width <= 0 || meta.height <= 0 || meta.width > 8192 || meta.height > 8192 ||
                typeof meta.keyFrame !== "boolean") throw new Error("视频参数无效");
            const generation = JSON.stringify([meta.generation, meta.screenEpoch, meta.codec, meta.width, meta.height]);
            if (v.generation !== generation) {
                resetDecoder();
                v.generation = generation;
                clearPicture(s);
            }
            if (!v.decoder) {
                if (!meta.keyFrame) return;
                const transport = v.transport;
                const config = { codec: meta.codec, codedWidth: meta.width, codedHeight: meta.height, optimizeForLatency: true };
                const support = await VideoDecoder.isConfigSupported(config);
                if (!active() || v.transport !== transport) return;
                if (!support.supported) throw new Error("浏览器不支持该 H.264 格式");
                const decoder = new VideoDecoder({
                    error(error) {
                        if (!active() || v.decoder !== decoder) return;
                        if (v.autoMoq && v.primary && v.failMoq) v.failMoq();
                        else fail(error);
                    },
                    output(frame) {
                        const m = v.metadata.get(frame.timestamp);
                        v.metadata.delete(frame.timestamp);
                        if (!active() || v.decoder !== decoder || !m || performance.now() - m.receivedAt >= 1000) {
                            frame.close();
                            return;
                        }
                        v.latest?.frame.close();
                        v.latest = {
                            frame,
                            meta: { ...m, controllable: v.primary },
                            latency: v.primary ? v.latency : null,
                            primary: v.primary,
                        };
                        if (!v.animation) v.animation = requestAnimationFrame(drawPending);
                    },
                });
                v.decoder = decoder;
                decoder.configure(config);
            }
            if (v.decoder.decodeQueueSize >= 24 || v.metadata.size >= 32) throw new Error("浏览器解码积压");
            v.metadata.set(timestamp, { ...meta, receivedAt: performance.now() });
            v.decoder.decode(new EncodedVideoChunk({ type: meta.keyFrame ? "key" : "delta", timestamp, data }));
        }, () => {
            if (!active() || v.transport !== "moq") return;
            // Keep the last frame visible, but never send gestures against it while recovering.
            invalidatePicture(s, true);
            resetDecoder();
        }, () => {
            if (!active()) return;
            resetDecoder();
            clearPicture(s);
            s.lastFrame = performance.now();
            setStatus("MoQ 视频未能持续播放，正在切换 HTTPS…");
        }, track => {
            if (!active()) return;
            invalidatePicture(s);
            resetDecoder();
            v.waitingCatalog = !track;
            v.primary = Boolean(track?.primary);
            s.lastFrame = performance.now();
            if (!track) setStatus("等待媒体目录提供视频来源…");
        });
        fail(new Error("媒体连接结束"));
    } catch (error) { fail(error); }
}
async function setMode(s) {
    s.modeEpoch = (s.modeEpoch || 0) + 1;
    stopVideo(s);
    clearPicture(s);
    updateActions();
    resetMetrics(s);
    updateSnapshotButtons(s);
    feedback("");
    s.lastFrame = performance.now();
    setStatus($("mode").value === "snapshot" ? "正在获取截图…" : "正在接收中继视频…");
    if ($("mode").value === "snapshot") await snapshot(s);
    else if (!wantsMoq(s) && !s.capabilities.videoSupported) setStatus("设备未声明视频能力，请切换截图。", true);
    else {
        void video(s);
        void startDragTransport(s);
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
        abort: new AbortController(), picture: null, actionBusy: false, source: {}, mediaSelection: new EventTarget() };
    session = s;
    resetMetrics(s);
    $("roomLabel").textContent = room;
    $("connect").disabled = true;
    $("room").disabled = true;
    $("token").disabled = true;
    $("disconnect").disabled = false;
    $("copyAiAccess").disabled = false;
    $("aiAccessStatus").textContent = "接入信息包含本房间控制令牌，只交给获授权的 AI 或使用者。";
    $("reconnect").hidden = true;
    setStatus("正在检查房间…");
    try {
        const capabilities = await (await request(s, "/status")).json();
        if (!current(s)) return;
        if (!capabilities.connected) throw new Error(errors.device_offline);
        s.capabilities = capabilities;
        s.instanceId = capabilities.instanceId;
        updateActions();
        const moqAvailable = supportedMoq && capabilities.mediaMoqSupported;
        for (const option of mediaTransport.options) {
            if (option.value === "moq" || option.value === "datagram") option.disabled = !moqAvailable;
        }
        if (mediaTransport.selectedOptions[0].disabled) mediaTransport.value = "auto";
        $("connectForm").hidden = true;
        $("credentialHint").hidden = true;
        panel.close();
        if (mediaTransport.value !== "auto" && wantsMoq(s)) void getMoq(s);
        updateMediaSources(s);
        s.watchdog = setInterval(() => {
            const drawTimeout = s.video?.failMoq ? MOQ_PLAY_STALL_MS : 6000;
            if (s.video && !s.video.waitingCatalog && performance.now() - s.lastFrame > drawTimeout) {
                if (s.video.failMoq) s.video.failMoq();
                else {
                    stopVideo(s); clearPicture(s);
                    setStatus("超过 6 秒没有新画面，请重新连接或切换截图。", true);
                }
            }
        }, 1000);
        if (!capabilities.videoSupported && !wantsMoq(s) && $("mode").value === "video") {
            s.autoSnapshot = true;
            $("mode").value = "snapshot";
        }
        await setMode(s);
    } catch (error) { if (current(s)) disconnect(error.message); }
}
$("connectForm").addEventListener("submit", event => {
    event.preventDefault();
    void connect({ token: $("token").value.trim(), room: $("room").value.trim() });
});
$("reconnect").addEventListener("click", () => { if (shared) void connect(access); });
$("mode").addEventListener("change", () => {
    if (session) session.autoSnapshot = false;
    $("modeSummary").textContent = `中继 · ${$("mode").value === "video" ? "视频" : "截图"}`;
    if (session?.capabilities) void setMode(session);
});
mediaTransport.addEventListener("change", () => {
    const s = session;
    if (!s?.capabilities) return;
    const useMoq = wantsMoq(s);
    const automatic = mediaTransport.value === "auto";
    if (useMoq) {
        if (!automatic) void getMoq(s);
        if (s.autoSnapshot && supportedVideo) {
            s.autoSnapshot = false;
            $("mode").value = "video";
        }
        s.mediaSelection.dispatchEvent(new Event("change"));
    } else {
        stopMoq(s);
    }
    const needsRestart = media => !useMoq || media?.transport !== "moq" || media.autoMoq !== automatic;
    if (s.audio && needsRestart(s.audio)) {
        stopAudio(s);
        void startAudio(s);
    }
    if ($("mode").value === "video" && needsRestart(s.video)) void setMode(s);
    updateMediaSources(s);
});
for (const kind of ["video", "audio"]) {
    $(`${kind}Source`).addEventListener("change", event => {
        const s = session;
        if (!s?.catalog) return;
        s.source[kind] = event.target.value || undefined;
        s.mediaSelection.dispatchEvent(new Event("change"));
        if (kind === "video" && $("mode").value === "video" && s.video?.transport !== "moq") void setMode(s);
        if (kind === "audio" && s.audio && s.audio.transport !== "moq") {
            stopAudio(s);
            void startAudio(s);
        }
    });
}
$("refresh").addEventListener("click", () => { if (session) void snapshot(session); });
$("disconnect").addEventListener("click", () => disconnect());

function picturePoint(rect, rotation, x, y) {
    const point = tapPoint(rect, x, y);
    return point && (rotation === 90 ? { x: point.y, y: 1 - point.x } : point);
}

function samePictureLayout(start) {
    const rect = canvas.getBoundingClientRect();
    return start.rotation === viewRotation &&
        ["left", "top", "width", "height"].every(key => Math.abs(rect[key] - start.rect[key]) <= 1);
}

async function sendAction(s, name, fields, label) {
    if (!current(s) || s.actionBusy) return;
    cancelPointer();
    s.actionBusy = true;
    updateActions();
    feedback(`正在发送${label}…`);
    try {
        const body = { requestId: crypto.randomUUID(), instanceId: s.instanceId, ...fields };
        const result = await (await request(s, `/actions/${name}`, { method: "POST",
            headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) })).json();
        if (!current(s)) return;
        feedback(result.status === "completed" ? `${label}已完成` : `${label}已受理，请确认画面。`);
        if ($("mode").value === "snapshot") await snapshot(s);
    } catch (error) {
        if (current(s)) feedback(`${error.message}（未自动重发操作）`, true);
    } finally {
        s.actionBusy = false;
        if (current(s)) updateActions();
    }
}
for (const button of document.querySelectorAll("[data-global-action]")) {
    button.addEventListener("click", () => {
        const s = session;
        if (s?.capabilities?.globalActionsSupported && !panel.open)
            void sendAction(s, "global", { action: button.dataset.globalAction }, button.textContent.trim());
    });
}

canvas.addEventListener("pointerdown", e => {
    if (floatMenuOpen) setFloatMenuOpen(false);
    if (!e.isPrimary) { cancelPointer(); return; }
    if (pointer) return;
    const s = session, picture = s?.picture;
    pointer = e.button === 0 && !panel.open && picture && picture.controllable !== false && !s.actionBusy
        ? { id: e.pointerId, x: e.clientX, y: e.clientY, at: performance.now(), moved: false,
            session: s, picture, rect: canvas.getBoundingClientRect(), rotation: viewRotation } : null;
    if (!pointer) return;
    e.preventDefault();
    canvas.setPointerCapture(e.pointerId);
    const drag = s.drag;
    if (drag?.ready() && $("mode").value === "video" && performance.now() - s.lastFrame <= 1000) {
        const point = picturePoint(pointer.rect, pointer.rotation, pointer.x, pointer.y);
        // Android decides whether this contact is a tap, a long press or a drag.
        if (point && drag.start(point, picture.screenEpoch)) pointer.drag = drag;
    }
});
canvas.addEventListener("pointermove", e => {
    const start = pointer;
    if (!start || start.id !== e.pointerId) return;
    if (Math.hypot(start.x - e.clientX, start.y - e.clientY) > MOVE_THRESHOLD) start.moved = true;
    if (!start.moved) return;
    const s = start.session;
    if (start.drag) {
        start.nextPoint = dragPoint(start, e);
        if (!start.moveRaf) start.moveRaf = requestAnimationFrame(() => {
            start.moveRaf = null;
            if (pointer !== start) return;
            if (!samePictureLayout(start)) cancelPointer();
            else if (performance.now() - s.lastFrame <= 1000) {
                start.drag.move(start.nextPoint);
            }
        });
    }
});
function dragPoint(start, e) {
    const {left, top, width, height} = start.rect;
    const x = Math.max(0, Math.min(1, (e.clientX - left) / width));
    const y = Math.max(0, Math.min(1, (e.clientY - top) / height));
    return start.rotation === 90 ? {x:y, y:1-x} : {x, y};
}
canvas.addEventListener("pointercancel", e => { if (pointer?.id === e.pointerId) cancelPointer(); });
canvas.addEventListener("lostpointercapture", e => { if (pointer?.id === e.pointerId) cancelPointer(); });
canvas.addEventListener("contextmenu", e => e.preventDefault());
canvas.addEventListener("pointerup", e => {
    const start = pointer;
    if (!start || start.id !== e.pointerId) return;
    pointer = null;
    const s = start.session, picture = start.picture, elapsed = performance.now() - start.at;
    const distance = Math.hypot(start.x - e.clientX, start.y - e.clientY);
    if (start.drag) {
        cancelAnimationFrame(start.moveRaf);
        // A stationary contact only needs a reliable release, with no final movement.
        const point = (start.moved || distance > MOVE_THRESHOLD) &&
            current(s) && samePictureLayout(start) && performance.now() - s.lastFrame <= 1000
            ? dragPoint(start, e) : null;
        start.drag.end(point);
        return;
    }
    if (!current(s) || !s.picture || s.actionBusy || panel.open ||
        s.picture.screenEpoch !== picture.screenEpoch) return;
    if (!samePictureLayout(start)) return;
    const from = picturePoint(start.rect, start.rotation, start.x, start.y);
    const to = picturePoint(start.rect, start.rotation, e.clientX, e.clientY);
    if (!from || !to) return;
    if (performance.now() - picture.drawnAt > 5000) { feedback("画面已过期，请先刷新再操作。", true); return; }
    const reference = picture.frameId ? { frameId: picture.frameId } : { screenEpoch: picture.screenEpoch };
    if (start.moved || distance > MOVE_THRESHOLD) {
        if (distance <= MOVE_THRESHOLD) return; // A gesture that returns to its origin is never a tap.
        if (!s.capabilities.swipeSupported) { feedback(errors.action_not_supported, true); return; }
        void sendAction(s, "swipe", { ...reference, from, to,
            durationMs: Math.round(Math.max(80, Math.min(400, elapsed))) }, "滑动");
    } else if (elapsed >= LONG_PRESS_MS) {
        if (!s.capabilities.swipeSupported) { feedback(errors.action_not_supported, true); return; }
        void sendAction(s, "swipe", { ...reference, from, to: from,
            durationMs: Math.round(Math.min(5000, elapsed)) }, "长按");
    } else if (s.capabilities.tapSupported !== false) {
        spawnGestureRipple(e.clientX, e.clientY);
        void sendAction(s, "tap", { ...reference, point: to }, "点击");
    }
});
async function startAudio(s) {
    const a = { abort: new AbortController(), context: new AudioContext({ latencyHint: "interactive", sampleRate: 48000 }),
        sources: new Set(), decoder: null, nextTime: 0 };
    s.audio = a;
    const active = () => current(s) && s.audio === a;
    const fail = (error) => { if (active()) { stopAudio(s); $("audioStatus").textContent = `声音已停止：${error.message}`; } };
    setAudioPlaying(true);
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
        const config = { codec: "opus", sampleRate: 48000, numberOfChannels: 2 };
        await readMedia(s, a, "audio", (packet, bytes) => {
            if (!active()) return;
            received(s, bytes);
            const { meta, timestamp, data } = mediaPacket(packet, s.instanceId, "audio");
            if (meta.codec !== "opus" || meta.sampleRate !== 48000 || meta.channels !== 2) throw new Error("声音参数无效");
            if (a.decoder.decodeQueueSize < 8) a.decoder.decode(new EncodedAudioChunk({ type: "key", timestamp, data }));
        }, () => {}, () => {
            $("audioStatus").textContent = "MoQ 声音不可用，正在切换 HTTPS…";
        }, track => {
            if (!active()) return;
            a.decoder.reset();
            for (const node of a.sources) {
                node.stop();
                node.disconnect();
            }
            a.sources.clear();
            a.nextTime = 0;
            if (track) a.decoder.configure(config);
            else $("audioStatus").textContent = "等待媒体目录提供音频来源…";
        });
        fail(new Error("音频连接结束"));
    } catch (error) { fail(error); }
}
$("sound").addEventListener("click", () => {
    const s = session;
    if (!s) return;
    if (s.audio) { stopAudio(s); $("audioStatus").textContent = "已静音。"; return; }
    void startAudio(s);
});
$("connection").addEventListener("click", () => openPanel("status", $("connection")));
$("copyAiAccess").addEventListener("click", async () => {
    const base = session?.base ?? (shared && validAccess(access)
        ? `/api/v1/remote-control/rooms/${encodeURIComponent(access.room)}` : null);
    const token = session?.token ?? (shared ? access.token : null);
    if (!base || !token) return;
    const apiBase = new URL(base, location.origin).href;
    const text = [
        "使用 Hub 中继控制此房间，仅执行我明确授权的操作。",
        `API 根地址：${apiBase}`,
        `专用指南：${apiBase}/guide`,
        `OpenAPI：${apiBase}/openapi.yaml`,
        `认证请求头：Authorization: Bearer ${token}`,
        "先携带此请求头 GET 专用指南，再读取 OpenAPI 和 /status；无需 Hub 管理员登录。",
        "只调用当前契约列出的接口。操作结果未知时不要自动重发，先重新截图观察。",
        "本信息含房间控制凭据，请勿公开。",
    ].join("\n");
    try {
        await navigator.clipboard.writeText(text);
        $("aiAccessStatus").textContent = "AI 接入信息已复制，包含控制令牌。";
    } catch {
        $("aiAccessStatus").textContent = "未能复制，请允许浏览器访问剪贴板后重试。";
    }
});
$("openPanel").addEventListener("click", () => openPanel("settings", $("openPanel")));
$("closePanel").addEventListener("click", () => panel.close());
panel.addEventListener("close", () => {
    cancelPointer();
    const target = focusMode ? $("floatNavToggle") : panelTrigger ?? $("openPanel");
    target?.focus();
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
$("floatOpenPanel")?.addEventListener("click", () => {
    setFloatMenuOpen(false);
    openPanel("settings", $("floatNavToggle"));
});
$("floatNavMenu")?.addEventListener("click", (e) => {
    if (e.target.closest("[data-global-action]")) {
        clearTimeout(floatCollapseTimer);
        floatCollapseTimer = setTimeout(() => setFloatMenuOpen(false), 4500);
    }
});
(() => {
    const nav = $("floatNav");
    const ball = $("floatNavToggle");
    if (!nav || !ball) return;
    let drag = null;
    ball.addEventListener("pointerdown", (e) => {
        if (e.button !== 0 && e.pointerType === "mouse") return;
        drag = { id: e.pointerId, startX: e.clientX, startY: e.clientY, rect: nav.getBoundingClientRect(), moved: false };
        ball.setPointerCapture(e.pointerId);
    });
    ball.addEventListener("pointermove", (e) => {
        if (!drag || e.pointerId !== drag.id) return;
        const dx = e.clientX - drag.startX;
        const dy = e.clientY - drag.startY;
        if (!drag.moved && Math.hypot(dx, dy) < 8) return;
        if (!drag.moved) {
            drag.moved = true;
            setFloatMenuOpen(false);
            nav.classList.add("dragging");
        }
        const vw = visualViewport?.width ?? innerWidth;
        const vh = visualViewport?.height ?? innerHeight;
        const x = Math.max(4, Math.min(vw - 50, drag.rect.left + dx));
        const y = Math.max(16, Math.min(vh - 64, drag.rect.top + dy));
        nav.style.left = `${x}px`;
        nav.style.right = "auto";
        nav.style.top = `${y}px`;
        nav.style.bottom = "auto";
    });
    const finish = (e) => {
        if (!drag || e.pointerId !== drag.id) return;
        const wasDrag = drag.moved;
        drag = null;
        nav.classList.remove("dragging");
        if (!wasDrag) {
            setFloatMenuOpen(!floatMenuOpen);
            return;
        }
        const vw = visualViewport?.width ?? innerWidth;
        const vh = visualViewport?.height ?? innerHeight;
        const rect = nav.getBoundingClientRect();
        floatPos = {
            side: (rect.left + rect.width / 2) < vw / 2 ? "left" : "right",
            yRatio: Math.max(0.08, Math.min(0.92, rect.top / Math.max(1, vh))),
        };
        try { localStorage.setItem(FLOAT_POS_STORAGE_KEY, JSON.stringify(floatPos)); } catch (_) {}
        applyFloatPos();
    };
    ball.addEventListener("pointerup", finish);
    ball.addEventListener("pointercancel", finish);
})();
if ($("interceptBack")) {
    $("interceptBack").checked = interceptBack;
    $("interceptBack").addEventListener("change", () => {
        interceptBack = $("interceptBack").checked;
        try { localStorage.setItem(INTERCEPT_BACK_STORAGE_KEY, String(interceptBack)); } catch (_) {}
        syncBackGuard();
    });
}
addEventListener("popstate", () => {
    if (releasingBackGuard) {
        releasingBackGuard = false;
        return;
    }
    if (!backGuardActive) return;
    if (interceptBack && focusMode) {
        try { history.pushState({ remoteBackGuard: true }, "", location.href); } catch (_) {}
        if (panel.open) {
            panel.close();
            return;
        }
        const s = session;
        if (s?.capabilities?.globalActionsSupported && !s.actionBusy) {
            void sendAction(s, "global", { action: "BACK" }, "返回");
        } else {
            feedback("已拦截返回，等待远程连接");
        }
    } else {
        backGuardActive = false;
    }
});
$("browserFullscreen").disabled = !document.fullscreenEnabled;
$("fullscreenHint").textContent = document.fullscreenEnabled ? "" : "当前浏览器不支持全屏，可使用专注模式。";
$("browserFullscreen").addEventListener("click", async () => {
    cancelPointer();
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
addEventListener("blur", cancelPointer);
visualViewport?.addEventListener("resize", updateViewport);
viewportOrientation.addEventListener("change", updateViewport);
new ResizeObserver(fitScreen).observe($("screenStage"));
setInterval(() => { if (session && !document.hidden) renderMetrics(); }, 500);
updateViewport();
addEventListener("pagehide", () => disconnect("连接已断开。", true));
// Opening another token link in this tab is a same-document navigation.
// Reload to release the old session and authenticate the new link.
const lastHash = location.hash;
addEventListener("hashchange", () => { if (location.hash !== lastHash) location.reload(); });
let bgDisconnectTimer = 0;
document.addEventListener("visibilitychange", () => {
    if (document.hidden && session) {
        clearTimeout(bgDisconnectTimer);
        bgDisconnectTimer = setTimeout(() => {
            if (document.hidden && session) {
                disconnect("页面已进入后台，连接已释放；点击重新连接即可恢复。", false);
            }
        }, 15_000);
    } else if (!document.hidden) {
        clearTimeout(bgDisconnectTimer);
    }
});
function spawnGestureRipple(clientX, clientY) {
    const layer = $("gestureLayer");
    const shell = $("screenShell");
    if (!layer || !shell) return;
    const rect = shell.getBoundingClientRect();
    const el = document.createElement("span");
    el.className = "gesture-ripple";
    el.style.left = `${clientX - rect.left}px`;
    el.style.top = `${clientY - rect.top}px`;
    layer.appendChild(el);
    setTimeout(() => el.remove(), 460);
}
$("toggleToken")?.addEventListener("click", () => {
    const input = $("token");
    const show = input.type === "password";
    input.type = show ? "text" : "password";
    $("toggleToken").textContent = show ? "隐藏" : "显示";
});
$("token")?.addEventListener("paste", (event) => {
    const text = event.clipboardData?.getData("text")?.trim() || "";
    if (!text.includes("room=") && !text.includes("token=")) return;
    try {
        const parsed = new URL(text, location.origin);
        const room = parsed.searchParams.get("room") || "";
        const hashParams = new URLSearchParams(parsed.hash.replace(/^#/, ""));
        const token = hashParams.get("token") || parsed.searchParams.get("token") || "";
        if (room && token) {
            event.preventDefault();
            $("room").value = room;
            $("token").value = token;
            feedback("已从链接自动识别房间与令牌");
        }
    } catch (_) {}
});
$("quickSound")?.addEventListener("click", () => $("sound")?.click());
$("quickRefresh")?.addEventListener("click", () => $("refresh")?.click());
$("emptyReconnect")?.addEventListener("click", () => {
    if (validAccess(access)) void connect(access);
    else {
        const room = $("room").value.trim();
        const token = $("token").value.trim();
        if (/^[A-Za-z0-9_\-]{1,64}$/.test(room) && /^[A-Fa-f0-9]{64}$/.test(token)) {
            void connect({ room, token });
        } else {
            openPanel("settings", $("openPanel"));
        }
    }
});
$("emptySnapshot")?.addEventListener("click", () => {
    $("mode").value = "snapshot";
    $("mode").dispatchEvent(new Event("change"));
    if (!session) $("emptyReconnect")?.click();
});
$("showMetricsHud")?.addEventListener("change", () => {
    const show = $("showMetricsHud").checked;
    if (session?.picture) $("liveMetrics").hidden = !show;
});
$("liveMetrics")?.addEventListener("click", () => {
    $("liveMetrics").classList.toggle("collapsed");
});
if (shared) void connect(access);
else openPanel("settings", $("openPanel"));
