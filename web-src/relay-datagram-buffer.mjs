import {readFile} from "node:fs/promises";

// Only the pinned draft-22 room bundle; the older camera player is unaffected.
export const relayDatagramBuffer = {
    name: "room-datagram-burst-buffer",
    setup(builder) {
        builder.onLoad({filter:/[\\/]@moq[\\/]relay-net[\\/]connection[\\/]connect\.js$/}, async ({path}) => {
            let contents=await readFile(path,"utf8");
            const from="    const quic = new WebTransport(target.url, target.options);";
            if (contents.split(from).length!==2) throw new Error("room WebTransport patch no longer matches");
            contents=contents.replace(from,from+`
    if ("incomingMaxBufferedDatagrams" in quic.datagrams) {
        quic.datagrams.incomingMaxBufferedDatagrams = 512;
    } else if ("incomingHighWaterMark" in quic.datagrams) {
        quic.datagrams.incomingHighWaterMark = 512;
    }`);
            return {contents,loader:"js"};
        });
        builder.onLoad({filter:/[\\/]@moq[\\/]relay-net[\\/]datagram\.js$/}, async ({path}) => {
            let contents=await readFile(path,"utf8");
            for (const [from,to] of [
                ["const MAX_BUFFERED = 64;","const MAX_BUFFERED = 512;"],
                ["const MAX_BYTES = 64 * 1024;","const MAX_BYTES = 512 * 1024;"],
            ]) {
                if (contents.split(from).length!==2) throw new Error("room Datagram buffer patch no longer matches");
                contents=contents.replace(from,to);
            }
            return {contents,loader:"js"};
        });
    },
};
