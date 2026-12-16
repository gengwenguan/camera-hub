const HEADER = 17;
const PAYLOAD = 1000 - HEADER;
const MAX_FRAME = 256 * 1024;
const MAX_FRAMES = 6;
const REPAIR_MAX_FRAMES = 16;
const REASSEMBLY_MS = 100;
const REPAIR_REASSEMBLY_MS = 200;

// A packed frame is the same AU envelope the stream path feeds to WebCodecs.
// Bound both sequence distance and residence time to avoid waiting for old media.
class Reassembly {
  frames = new Map();
  newest = 0;
  next = 0;
  retired = 0;
  gapDeadline = Infinity;

  constructor(windowMs, maxFrames) {
    this.windowMs = windowMs;
    this.maxFrames = maxFrames;
  }

  push(packet, now) {
    const bytes = packet.payload;
    if (bytes.byteLength <= HEADER || bytes.byteLength > HEADER + PAYLOAD) return;
    const head = new DataView(bytes.buffer, bytes.byteOffset, HEADER);
    const id = head.getUint32(0), index = head.getUint16(4), count = head.getUint16(6);
    const flag = head.getUint8(8), pts = Number(head.getBigUint64(9));
    const size = bytes.byteLength - HEADER;
    if (id <= this.retired || index >= count || flag > 1 || !Number.isSafeInteger(pts) ||
        (count - 1) * PAYLOAD >= MAX_FRAME ||
        (index + 1 === count ? index * PAYLOAD + size > MAX_FRAME : size !== PAYLOAD) ||
        packet.timestamp.value !== id * 65536 + index) return;

    this.newest = Math.max(this.newest, id);
    const oldest = this.newest - this.maxFrames + 1;
    if (id < oldest) return;
    for (const key of this.frames.keys()) {
      if (key < oldest) this.frames.delete(key);
    }
    let frame = this.frames.get(id);
    if (!frame) {
      frame = {id, pts, key: flag === 1, at: now, parts: new Array(count), remaining: count, size: 0};
      this.frames.set(id, frame);
    }
    if (frame.expired || frame.pts !== pts || frame.key !== (flag === 1) || frame.parts.length !== count ||
        frame.parts[index]) return;
    frame.parts[index] = bytes.subarray(HEADER);
    frame.size += size;
    frame.remaining--;
    // A later frame already shows there is a gap. Waiting starts then,
    // even if the first fragment of the expected frame arrives much later.
    if (this.next) this.gapDeadline = Math.min(this.gapDeadline, now + this.windowMs);
  }

  take(now) {
    let waiting = false, expired = false;
    if (this.next) {
      const frame = this.frames.get(this.next);
      if (frame?.remaining === 0 && !frame.expired && now < this.gapDeadline) return this.assemble(frame);
      waiting = now < this.gapDeadline && this.newest - this.next < this.maxFrames;
      if (!waiting) {
        this.retired = this.next;
        this.frames.delete(this.retired);
        this.next = 0;
        expired = true;
      }
    }
    let key, deadline = Infinity;
    for (const frame of this.frames.values()) {
      if (frame.expired) continue;
      if (now >= frame.at + this.windowMs) {
        // Keep a tombstone inside the sequence window so late fragments
        // cannot start a new assembly deadline for this frame.
        frame.expired = true;
        frame.parts.length = 0;
        // Includes an entirely lost initial IDR: deltas cannot start decoding.
        expired = true;
      } else if (frame.key && !frame.remaining) {
        if (!key || frame.id > key.id) key = frame;
      } else {
        deadline = Math.min(deadline, frame.at + this.windowMs);
      }
    }
    // A complete IDR can replace the missing frames without requesting
    // another key. Signal the discontinuity before passing it to the decoder.
    if (key) return {...this.assemble(key), expired: expired || waiting};
    return {deadline: waiting ? this.gapDeadline : deadline, expired};
  }

  assemble(frame) {
    this.gapDeadline = Infinity;
    for (const [id, buffered] of this.frames) {
      if (id <= frame.id) this.frames.delete(id);
      else this.gapDeadline = Math.min(this.gapDeadline, buffered.at + this.windowMs);
    }
    this.retired = frame.id;
    this.next = frame.id + 1;
    const bytes = new Uint8Array(frame.size);
    let offset = 0;
    for (const part of frame.parts) {
      bytes.set(part, offset);
      offset += part.byteLength;
    }
    return {frame: {bytes, pts: frame.pts, key: frame.key}};
  }
}

export async function readVideoDatagrams(track, accept, lost, {repair = false} = {}) {
  // Count and time are separate bounds. Six frames can arrive in <100 ms
  // at 60 fps (or in one network burst), before a valid repair comes back.
  // Keep the 200 ms deadline; a larger count does not add playout delay.
  const reassembly = new Reassembly(
    repair ? REPAIR_REASSEMBLY_MS : REASSEMBLY_MS,
    repair ? REPAIR_MAX_FRAMES : MAX_FRAMES,
  );
  const timeout = Symbol();
  let pending;
  try {
    for (;;) {
      const now = performance.now();
      const {frame, deadline, expired} = reassembly.take(now);
      if (expired) lost(!frame);
      if (frame) {
        await accept(frame.bytes, frame.pts, frame.key);
        continue;
      }
      pending ??= track.recv();
      let packet, timer;
      try {
        packet = Number.isFinite(deadline) ? await Promise.race([
          pending, new Promise((resolve) => { timer = setTimeout(resolve, Math.max(0, deadline - now), timeout); }),
        ]) : await pending;
      } finally {
        clearTimeout(timer);
      }
      if (packet === timeout) continue;
      if (!packet) return;
      pending = undefined;
      reassembly.push(packet, performance.now());
    }
  } finally {
    track.close();
  }
}
