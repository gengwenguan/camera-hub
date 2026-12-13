import { Clock, Errors, Origin, Path, Time } from "@moq/relay-net";
import { connect } from "./node_modules/@moq/relay-net/connection/connect.js";
import {readVideoDatagrams} from "./video-datagrams.mjs";

const VERSION = "moq-transport-22";
const MAX_BYTES = { video: 256 * 1024, audio: 16 * 1024 };
const ranges = {
    video: [{ start: { live: { min: Clock.Duration.ZERO, max: Clock.Duration.millis(500) } } }],
    audio: [{ start: { live: { min: Clock.Duration.ZERO, max: Clock.Duration.millis(60) } },
        order: "ascending" }],
};

export async function open({ url, namespace, ticket, signal, datagrams = false, requestKey = () => {} }) {
    const subscriber = new Origin.Producer();
    let session, broadcast;
    const close = () => {
        signal.removeEventListener("abort", close);
        session?.close();
        broadcast?.close();
        subscriber.close();
    };
    try {
        signal.throwIfAborted();
        signal.addEventListener("abort", close, { once: true });
        session = await connect({
            url, versions: [VERSION], websocket: { enabled: false },
            tokens: [ticket], consume: subscriber, signal,
        });
        signal.throwIfAborted();
        if (session.version !== VERSION) throw new Error("MoQ 协议版本不匹配");
        broadcast = await subscriber.request(Path.from(namespace)).broadcast();
        signal.throwIfAborted();
        return {
            datagrams,
            async read(kind, signal, accept, gap) {
                signal.throwIfAborted();
                if (datagrams) {
                    const track=broadcast.datagrams(`${kind}-datagram`);
                    const stop=()=>track.close();
                    signal.addEventListener("abort",stop,{once:true});
                    try {
                        if (kind==="video") {
                            await readVideoDatagrams(track,accept,(request)=>{
                                gap();
                                if (request) requestKey();
                            });
                        } else {
                            let last=-1n;
                            for (;;) {
                                const packet=await track.recv();
                                signal.throwIfAborted();
                                if (!packet) break;
                                if (packet.payload.byteLength>1000) throw new Error("音频 Datagram 过大");
                                const timestamp=BigInt(packet.timestamp.value);
                                if (timestamp<=last) continue;
                                last=timestamp;
                                await accept(packet.payload);
                            }
                        }
                        signal.throwIfAborted();
                        throw new Error("MoQ Datagram 媒体已结束");
                    } finally {
                        signal.removeEventListener("abort",stop);
                        stop();
                    }
                }
                const track = broadcast.track(kind).subscribe({ ranges: ranges[kind] });
                const stop = () => track.close();
                signal.addEventListener("abort", stop, { once: true });
                try {
                    const reader = track.ordered();
                    let last = -1n;
                    for (;;) {
                        const item = await reader.nextItem();
                        signal.throwIfAborted();
                        if (!item) throw new Error("MoQ 媒体已结束");
                        if (item.kind === "gap") {
                            gap();
                            continue;
                        }
                        if (item.kind !== "group") throw new Error("无效的 MoQ 媒体组");
                        const group = item.group;
                        try {
                            while (true) {
                                const frame = await group.readFrame();
                                signal.throwIfAborted();
                                if (!frame) break;
                                if (frame.payload.byteLength > MAX_BYTES[kind]) throw new Error("MoQ 媒体包过大");
                                const timestamp = BigInt(frame.timestamp.value);
                                if (timestamp > last) {
                                    last = timestamp;
                                    await accept(frame.payload);
                                }
                                if (kind === "audio") break;
                            }
                        } catch (error) {
                            if (!(error instanceof Errors.Stream)) throw error;
                            gap();
                        } finally { group.close(); }
                    }
                } finally {
                    signal.removeEventListener("abort", stop);
                    stop();
                }
            },
        };
    } catch (error) {
        close();
        throw error;
    }
}

export async function openDrag({url, namespace, ticket, signal}) {
    const publisher = new Origin.Producer();
    let session, seq = 1, move = 1, anchor, closed = false;
    const close = () => {
        if (closed) return;
        closed = true;
        signal.removeEventListener("abort", close);
        session?.close();
        publisher.close();
    };
    try {
        signal.throwIfAborted();
        signal.addEventListener("abort", close, {once:true});
        const route = publisher.route(Path.from(namespace));
        const commands = route.broadcast.createTrack("commands", {
            priority:32, maxAge:Clock.Duration.millis(5000),
        });
        const moves = route.broadcast.createDatagrams("drag-moves", {priority:32});
        if (!commands || !moves) throw new Error("无法建立拖动轨道");
        const wanted = commands.demand().wanted;
        const encoder = new TextEncoder();
        session = await connect({url, versions:[VERSION], websocket:{enabled:false},
            tokens:[ticket], publish:publisher.consume(), signal});
        signal.throwIfAborted();
        if (session.version !== VERSION) throw new Error("MoQ 协议版本不匹配");
        const done = Promise.resolve(session.closed).then(close);
        const ready = () => !closed && wanted.peek() && moves.priority.peek() !== undefined;
        const boundary = (body) => {
            if (closed) return;
            try {
                commands.writeFrame({timestamp:Time.Timestamp.unscaled(seq),
                    payload:encoder.encode(JSON.stringify(body))});
                seq++;
            } catch {
                close();
            }
        };
        return {
            ready, done, close,
            start(point, screenEpoch) {
                if (!ready() || anchor !== undefined) return false;
                anchor = seq;
                boundary({phase:"start", point, screenEpoch});
                return !closed;
            },
            move(point) {
                if (!ready() || anchor === undefined) return;
                try {
                    moves.write({timestamp:Time.Timestamp.unscaled(move++),
                        payload:encoder.encode(JSON.stringify({afterCommandSeq:anchor, point}))});
                } catch {
                    close();
                }
            },
            end(point) {
                if (anchor === undefined) return;
                anchor = undefined;
                boundary(point ? {phase:"end", point} : {phase:"cancel"});
            },
        };
    } catch (error) {
        close();
        throw error;
    }
}
