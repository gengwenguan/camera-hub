// HTTP chunks need not align with the relay's length-prefixed records.
// Offsets are relative to the sample start. Include the two edges so that
// no-picture and end-of-window freezes are measured too. Exactly 200 ms is OK.
export function drawGapMetrics(offsets, durationMs) {
    const threshold = 200;
    let previous = 0, longest = 0, stalls = 0, total = 0;
    function observe(next) {
        const gap = next - previous;
        longest = Math.max(longest, gap);
        if (gap > threshold) { stalls++; total += gap; }
        previous = next;
    }
    for (const at of offsets) observe(at);
    observe(durationMs);
    const round = ms => Math.round(ms * 10) / 10;
    return {stallThresholdMs:threshold, stalls, stallMs:round(total), longestGapMs:round(longest)};
}

export async function readRecords(body, maxSize, consume) {
    const reader = body.getReader();
    const prefix = new Uint8Array(4);
    let prefixUsed = 0, packet = null, used = 0;
    try {
        for (;;) {
            const { value, done } = await reader.read();
            if (done) {
                if (prefixUsed || packet) throw new Error("媒体数据被截断");
                return;
            }
            let offset = 0;
            while (offset < value.length) {
                if (!packet) {
                    const n = Math.min(4 - prefixUsed, value.length - offset);
                    prefix.set(value.subarray(offset, offset + n), prefixUsed);
                    offset += n;
                    prefixUsed += n;
                    if (prefixUsed !== 4) continue;
                    const size = new DataView(prefix.buffer).getUint32(0);
                    if (size < 5 || size > maxSize) throw new Error("媒体包长度无效");
                    packet = new Uint8Array(size);
                    prefixUsed = 0;
                    used = 0;
                }
                const n = Math.min(packet.length - used, value.length - offset);
                packet.set(value.subarray(offset, offset + n), used);
                offset += n;
                used += n;
                if (used === packet.length) {
                    await consume(packet);
                    packet = null;
                }
            }
        }
    } finally {
        await reader.cancel().catch(() => {});
        reader.releaseLock();
    }
}

export function mediaPacket(packet, instanceId, type) {
    if (packet.byteLength < 5) throw new Error("媒体包长度无效");
    const length = new DataView(packet.buffer, packet.byteOffset, packet.byteLength).getUint32(0);
    if (!length || length > 4096 || length + 4 >= packet.byteLength) throw new Error("媒体帧头无效");
    const meta = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(packet.subarray(4, 4 + length)));
    const timestamp = Number(meta.timestampUs);
    if (meta.version !== 1 || meta.type !== type || meta.instanceId !== instanceId ||
        !Number.isSafeInteger(timestamp) || timestamp < 0) throw new Error("设备实例或媒体格式已变化，请重新连接");
    return { meta, timestamp, data: packet.subarray(4 + length) };
}

export function tapPoint(rect, clientX, clientY) {
    if (rect.width <= 0 || rect.height <= 0) return null;
    const x = (clientX - rect.left) / rect.width, y = (clientY - rect.top) / rect.height;
    return x >= 0 && x <= 1 && y >= 0 && y <= 1 ? { x, y } : null;
}

const CLOCK_LIFETIME_MS = 30_000;
const MAX_PROBE_RTT_MS = 250;
const STALE_DRAW_MS = 1_000;
const METRICS_WINDOW_MS = 3_000;

function clockMs(value) {
    if (typeof value !== "string" || !/^(0|[1-9]\d*)$/.test(value)) return null;
    const us = Number(value);
    return Number.isSafeInteger(us) ? us / 1000 : null;
}

export class VideoLatency {
    constructor() {
        this.samples = [];
        this.frames = [];
    }

    best(now) {
        this.samples = this.samples.filter(sample => now - sample.at < CLOCK_LIFETIME_MS);
        return this.samples.reduce((best, sample) =>
            !best || sample.error <= best.error ? sample : best, null);
    }

    calibrate(reply, instance, start, end) {
        if (reply?.instanceId !== instance) return;
        const phoneStart = clockMs(reply.receiveTimeUs), phoneEnd = clockMs(reply.sendTimeUs);
        if (phoneStart === null || phoneEnd === null || phoneEnd < phoneStart) return;
        const rtt = end - start - (phoneEnd - phoneStart);
        if (rtt < 0 || rtt > MAX_PROBE_RTT_MS) return;
        const sample = { at: end, offset: (start + end - phoneStart - phoneEnd) / 2, error: rtt / 2 };
        const previous = this.best(end);
        if (!previous || Math.abs(previous.offset - sample.offset) > previous.error + sample.error + 1) {
            this.samples = [];
            this.clearFrames();
        }
        this.samples.push(sample);
    }

    clearFrames() { this.frames = []; }

    draw(now, timestampUs) {
        this.frames = this.frames.filter(frame => now - frame.at <= METRICS_WINDOW_MS);
        this.frames.push({ at: now, delta: now - timestampUs / 1000 });
    }

    read(now) {
        const clock = this.best(now);
        if (!clock || now - (this.frames.at(-1)?.at ?? -Infinity) > STALE_DRAW_MS) return null;
        const times = this.frames
            .filter(frame => now - frame.at <= METRICS_WINDOW_MS)
            .map(frame => frame.delta - clock.offset)
            .filter(ms => ms >= -clock.error - 1)
            .map(ms => Math.max(0, ms))
            .sort((a, b) => a - b);
        if (!times.length) return null;
        const mid = Math.floor(times.length / 2);
        const median = times.length % 2 ? times[mid] : (times[mid - 1] + times[mid]) / 2;
        return { ms: Math.round(median), error: Math.ceil(clock.error + 1) };
    }
}
