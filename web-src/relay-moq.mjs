import { Clock, Errors, Origin, Path, Time } from "@moq/relay-net";
import { connect } from "./node_modules/@moq/relay-net/connection/connect.js";
import {readVideoDatagrams} from "./video-datagrams.mjs";
import {decodeCatalog, selectTrack} from "./media-catalog.mjs";

const VERSION = "moq-transport-22";
const MAX_BYTES = { video: 256 * 1024, audio: 16 * 1024 };
const ranges = {
    video: [{ start: { live: { min: Clock.Duration.ZERO, max: Clock.Duration.millis(500) } } }],
    audio: [{ start: { live: { min: Clock.Duration.ZERO, max: Clock.Duration.millis(60) } },
        order: "ascending" }],
};

function waitForChange(signal, timeout) {
    if (signal.aborted) return Promise.resolve();
    return new Promise(resolve => {
        const finish = () => {
            signal.removeEventListener("abort", finish);
            clearTimeout(timer);
            resolve();
        };
        const timer = timeout === undefined ? undefined : setTimeout(finish, timeout);
        signal.addEventListener("abort", finish, {once: true});
    });
}

export async function open({ url, namespace, catalogTrack, ticket, signal, requestKey = () => {} }) {
    const subscriber = new Origin.Producer();
    const closed = new AbortController();
    const listeners = new Set();
    let session, broadcast, directory, snapshot;
    const stop = () => close(signal.reason);
    const close = (reason) => {
        if (closed.signal.aborted) return;
        closed.abort(reason);
        signal.removeEventListener("abort", stop);
        directory?.close();
        session?.close();
        broadcast?.close();
        subscriber.close();
        listeners.clear();
    };
    try {
        signal.throwIfAborted();
        signal.addEventListener("abort", stop, { once: true });
        session = await connect({
            url, versions: [VERSION], websocket: { enabled: false },
            tokens: [ticket], consume: subscriber, signal,
        });
        signal.throwIfAborted();
        if (session.version !== VERSION) throw new Error("MoQ 协议版本不匹配");
        broadcast = await subscriber.request(Path.from(namespace)).broadcast();
        signal.throwIfAborted();
        directory = broadcast.track(catalogTrack).subscribe({
            ranges: [{start:{live:{min: Clock.Duration.ZERO, max: Clock.Duration.ZERO}}, priority:100}],
        });
        const follow = async () => {
            const reader = directory.ordered();
            while (!closed.signal.aborted) {
                const item = await reader.nextItem();
                if (item?.kind === "gap") continue;
                if (item?.kind !== "group") throw new Error("MoQ 媒体目录已结束");
                const group = item.group;
                try {
                    const frame = await group.readFrame();
                    if (!frame) continue;
                    const next = decodeCatalog(frame.payload, frame.timestamp.value);
                    if (snapshot && next.revision <= snapshot.revision) continue;
                    snapshot = next;
                    for (const notify of listeners) notify(snapshot);
                } catch (error) {
                    if (!(error instanceof Errors.Stream)) throw error;
                } finally { group.close(); }
            }
        };
        void follow().catch(close);
        void Promise.resolve(session.closed).then(() => close(new Error("MoQ 连接已结束")), close);
        const observe = (notify) => {
            if (closed.signal.aborted) return () => {};
            listeners.add(notify);
            if (snapshot) notify(snapshot);
            return () => listeners.delete(notify);
        };
        const readTrack = async (selected, signal, accept, gap) => {
                const {kind, name, transport, primary} = selected;
                signal.throwIfAborted();
                if (transport === "datagram") {
                    const track=broadcast.datagrams(name);
                    const stop=()=>track.close();
                    signal.addEventListener("abort",stop,{once:true});
                    try {
                        if (kind==="video") {
                            await readVideoDatagrams(track,accept,(request)=>{
                                gap();
                                if (request && primary) requestKey();
                            }, {repair: true});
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
                const track = broadcast.track(name).subscribe({ ranges: ranges[kind] });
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
        };
        return {
            observe,
            closed: closed.signal,
            async read(kind, signal, accept, gap, {preference, sourceId, onTrack, selection, strict=false}) {
                const lifetime = AbortSignal.any([signal, closed.signal]);
                let selected, ready = false, change = new AbortController();
                const refresh = () => {
                    if (!snapshot) return;
                    let next = selectTrack(snapshot.tracks, kind,
                        selection ? selection.preference() : preference,
                        selection ? selection.source(kind) : sourceId);
                    if (strict && next?.transport !== preference) next=undefined;
                    if (ready && next?.name === selected?.name) return;
                    ready = true;
                    selected = next;
                    const previous = change;
                    change = new AbortController();
                    previous.abort();
                };
                const unobserve = observe(refresh);
                selection?.events.addEventListener("change", refresh);
                try {
                    for (;;) {
                        lifetime.throwIfAborted();
                        const track = selected;
                        const changed = change.signal;
                        const attempt = AbortSignal.any([lifetime, changed]);
                        if (ready) onTrack(track);
                        if (!track) {
                            await waitForChange(attempt);
                            continue;
                        }
                        try {
                            await readTrack(track, attempt, packet => {
                                attempt.throwIfAborted();
                                return accept(packet, track);
                            }, () => { if (!attempt.aborted) gap(); });
                            throw new Error("MoQ 媒体已结束");
                        } catch (error) {
                            lifetime.throwIfAborted();
                            // The track's FIN may arrive before its Catalog revision.
                            if (!changed.aborted) await waitForChange(attempt, 750);
                            lifetime.throwIfAborted();
                            if (!changed.aborted) throw error;
                        }
                    }
                } finally {
                    selection?.events.removeEventListener("change", refresh);
                    unobserve();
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
