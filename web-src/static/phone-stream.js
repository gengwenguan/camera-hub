// HTTP chunks need not align with the relay's length-prefixed records.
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
