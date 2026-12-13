use super::*;
use bytes::{BufMut, BytesMut};
use moq_net_v22::{Timestamp, datagram::Source};

fn fragment(id: u32, index: u16, count: u16, key: bool) -> datagram::Datagram {
    let mut b = BytesMut::new();
    b.put_u32(id);
    b.put_u16(index);
    b.put_u16(count);
    b.put_u8(u8::from(key));
    b.put_u64(id as u64);
    b.resize(if index + 1 < count { 1000 } else { 20 }, 7);
    datagram::Datagram::new(
        Timestamp::unscaled((id as u64) << 16 | index as u64),
        b.freeze(),
    )
}

#[test]
fn fragments_remain_independent_immutable_and_age_bounded() {
    let now = Instant::now();
    let a = fragment(1, 0, 267, true);
    validate(media::Kind::Video, &a, "phone").unwrap();
    let shared = kio::Shared::new(Cache::default());
    let mut fast = Reader {
        cache: shared.clone(),
        kind: media::Kind::Video,
        sequence: 1,
    };
    let mut slow = fast.clone();
    shared.lock().push(media::Kind::Video, a.clone(), now);
    let take = |r: &mut Reader| match r.poll_datagram(&kio::Waiter::noop(), 1000, None) {
        Poll::Ready(Ok(Some(p))) => p,
        _ => panic!("missing first fragment before last was sent"),
    };
    let original = take(&mut fast);
    assert_eq!(original, a);
    assert_eq!(original.payload.as_ptr(), a.payload.as_ptr());
    let mut different = a.clone();
    different.payload = bytes::Bytes::from(vec![8; 1000]);
    shared.lock().push(
        media::Kind::Video,
        different,
        now + Duration::from_millis(50),
    );
    assert_eq!(shared.read().queue.len(), 1);
    assert_eq!(take(&mut slow), a);
    assert!(
        fast.poll_datagram(&kio::Waiter::noop(), 1000, None)
            .is_pending()
    );
    shared.lock().prune(now + AGE, AGE);
    assert_eq!(shared.read().bytes, 0);
    assert!(shared.read().queue.is_empty());
}

#[test]
fn malformed_fragments_are_rejected_and_cache_drops_old_gops() {
    for invalid in [
        fragment(0, 0, 1, true),
        fragment(1, 1, 1, true),
        fragment(1, 0, 500, true),
    ] {
        assert!(validate(media::Kind::Video, &invalid, "phone").is_err());
    }
    let mut invalid = fragment(1, 0, 1, true);
    invalid.timestamp = Timestamp::unscaled(8);
    assert!(validate(media::Kind::Video, &invalid, "phone").is_err());
    let mut cache = Cache::default();
    let now = Instant::now();
    for id in 1..1000 {
        cache.push(media::Kind::Video, fragment(id, 0, 2, id == 1), now);
        assert!(cache.queue.len() <= VIDEO_PACKETS && cache.bytes <= VIDEO_BYTES);
    }
    cache.push(media::Kind::Video, fragment(1000, 0, 2, true), now);
    assert_eq!(cache.queue.len(), 1);
    cache.push(media::Kind::Video, fragment(2, 1, 2, false), now);
    assert_eq!(cache.queue.len(), 1);
    cache.clear();
    assert_eq!(cache.bytes, 0);
}

#[test]
fn output_limits_end_the_track_instead_of_corrupting_or_splitting_an_object() {
    let shared = kio::Shared::new(Cache::default());
    shared
        .lock()
        .push(media::Kind::Video, fragment(1, 0, 2, true), Instant::now());
    let mut reader = Reader {
        cache: shared.clone(),
        kind: media::Kind::Video,
        sequence: 1,
    };
    assert!(matches!(
        reader.poll_datagram(&kio::Waiter::noop(), 999, None),
        Poll::Ready(Err(_))
    ));
    assert!(matches!(
        reader.poll_datagram(&kio::Waiter::noop(), 1000, Some(65536)),
        Poll::Ready(Ok(None))
    ));
    shared.lock().closed = true;
    assert!(matches!(
        reader.poll_datagram(&kio::Waiter::noop(), 1000, None),
        Poll::Ready(Ok(None))
    ));
}
