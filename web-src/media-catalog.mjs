const ID = /^[A-Za-z0-9_-]{1,64}$/;

export function decodeCatalog(payload, revision) {
    if (!payload || payload.byteLength > 16 * 1024) throw new Error("MoQ 媒体目录大小无效");
    const catalog = JSON.parse(new TextDecoder("utf-8", {fatal: true}).decode(payload));
    if (catalog?.version !== 1 || catalog.timescale !== 1000000 || !Number.isSafeInteger(catalog.revision) ||
        catalog.revision < 0 || BigInt(catalog.revision) !== BigInt(revision) ||
        !Array.isArray(catalog.tracks) || catalog.tracks.length > 8) throw new Error("MoQ 媒体目录无效");
    const names = new Set(), sources = new Map(), primary = new Map();
    for (const track of catalog.tracks) {
        const {name, sourceId, kind, transport, primary: isPrimary, packaging} = track;
        if (typeof name !== "string" || typeof sourceId !== "string" || !ID.test(name) ||
            !ID.test(sourceId) || names.has(name) || typeof isPrimary !== "boolean" ||
            !["video", "audio"].includes(kind) || !["stream", "datagram"].includes(transport)) {
            throw new Error("MoQ 媒体轨道无效");
        }
        const format = kind === "audio" ? "ai-control.audio.v1" :
            transport === "datagram" ? "ai-control.screen.fragments.v1" : "ai-control.screen.v1";
        const variants = sources.get(sourceId) ?? [];
        if (packaging !== format || variants.some(other =>
            other.kind !== kind || other.primary !== isPrimary || other.transport === transport) ||
            (isPrimary && primary.has(kind) && primary.get(kind) !== sourceId)) {
            throw new Error("MoQ 媒体来源无效");
        }
        variants.push(track);
        sources.set(sourceId, variants);
        if (isPrimary) primary.set(kind, sourceId);
        names.add(name);
    }
    return catalog;
}

export function mediaSources(tracks, kind) {
    const ids = new Map();
    for (const { kind: itemKind, sourceId, primary } of tracks) {
        if (itemKind === kind) ids.set(sourceId, {sourceId, primary});
    }
    return [...ids.values()].sort((a, b) => Number(b.primary) - Number(a.primary) ||
        a.sourceId.localeCompare(b.sourceId));
}

export function selectTrack(tracks, kind, preference, sourceId) {
    const sources = mediaSources(tracks, kind);
    const source = sourceId ? sources.find(item => item.sourceId === sourceId) : sources[0];
    if (!source) return undefined;
    const variants = tracks.filter(track => track.sourceId === source.sourceId);
    return variants.find(track => track.transport === preference) ?? variants[0];
}
