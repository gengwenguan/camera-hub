//! Test-only downlink parity. Original data still leaves on its usual send turn.
//! No upstream change, no parity repair, and no new wire type in a release APK.
use super::super::*;
use bytes::Bytes;
use moq_net_v22::Timestamp;

const HEADER: usize = 17;
const BODY: usize = 983;
const WIDTH: usize = 12;
pub(super) fn parity(cache: &Cache, last: &Stored, now: Instant) -> Option<Stored> {
    let data = &last.packet.payload;
    let id = last.packet.timestamp.value() >> 16;
    let index = u16::from_be_bytes([data[4], data[5]]) as usize;
    let count = u16::from_be_bytes([data[6], data[7]]) as usize;
    if count < 2 || count > 267 {
        return None;
    }
    let stripes = count.div_ceil(WIDTH);
    let stripe = index % stripes;
    if index + stripes < count {
        return None;
    }
    // Interleave shards of a large IDR across independent XORs. The XOR of
    // lengths recovers the exact final short shard, including its byte length.
    let marker = 0x8000 | stripe as u16;
    let mut payload = vec![0u8; HEADER + 2 + BODY];
    payload[..HEADER].copy_from_slice(&data[..HEADER]);
    payload[4..6].copy_from_slice(&marker.to_be_bytes());
    payload[8] |= 2;
    let mut length = 0u16;
    let mut seen = 0u16;
    let mut oldest = last.at;
    for original in &cache.queue {
        if original.packet.timestamp.value() >> 16 != id {
            continue;
        }
        let b = &original.packet.payload;
        let i = u16::from_be_bytes([b[4], b[5]]) as usize;
        if i >= count || i % stripes != stripe {
            continue;
        }
        if b[6..HEADER] != data[6..HEADER] || b.len() <= HEADER || b.len() > HEADER + BODY {
            return None;
        }
        let bit = 1 << (i / stripes);
        if seen & bit != 0 {
            return None;
        }
        seen |= bit;
        length ^= (b.len() - HEADER) as u16;
        oldest = oldest.min(original.at);
        for (dst, src) in payload[HEADER + 2..].iter_mut().zip(&b[HEADER..]) {
            *dst ^= *src;
        }
    }
    let parts = (count - stripe).div_ceil(stripes);
    if seen != (1 << parts) - 1 || now.saturating_duration_since(oldest) >= super::COPY_DEADLINE {
        return None;
    }
    payload[HEADER..HEADER + 2].copy_from_slice(&length.to_be_bytes());
    Some(Stored {
        sequence: last.sequence,
        at: oldest,
        packet: datagram::Datagram::new(
            Timestamp::unscaled((id << 16) | u64::from(marker)),
            Bytes::from(payload),
        ),
    })
}
