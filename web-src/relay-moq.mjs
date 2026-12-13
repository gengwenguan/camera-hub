import { Clock, Errors, Origin, Path } from "@moq/relay-net";
import { connect } from "./node_modules/@moq/relay-net/connection/connect.js";

const VERSION = "moq-transport-22";
const MAX_BYTES = { video: 256 * 1024, audio: 16 * 1024 };
const ranges = {
    video: [{ start: { live: { min: Clock.Duration.ZERO, max: Clock.Duration.millis(500) } } }],
    audio: [{ start: { live: { min: Clock.Duration.ZERO, max: Clock.Duration.millis(60) } },
        order: "ascending" }],
};

export async function open({ url, namespace, ticket, signal }) {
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
            async read(kind, signal, accept, gap) {
                signal.throwIfAborted();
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
