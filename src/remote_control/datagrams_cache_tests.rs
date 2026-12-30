use super::*;
use bytes::{BufMut, BytesMut};
use moq_net_v22::{Timestamp, datagram::Source};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static BYTES: Cell<Option<usize>> = const { Cell::new(None) };
}
struct CountAllocations;

unsafe impl GlobalAlloc for CountAllocations {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = BYTES.try_with(|n| {
            if let Some(current) = n.get() {
                n.set(Some(current + layout.size()));
            }
        });
        // SAFETY: forward the original layout to the system allocator.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: allocations for this pointer were delegated to System.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static TEST_ALLOCATOR: CountAllocations = CountAllocations;

pub(super) fn fragment(id: u32, index: u16, count: u16, key: bool) -> datagram::Datagram {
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

fn video_reader(cache: kio::Shared<Cache>, start: u64) -> Reader {
    Reader {
        cache,
        gop_prefix_probe: false,
        probe: experiments::Probe::default(),
        pressure: Default::default(),
        kind: media::Kind::Video,
        start,
        sequence: start,
        retries: BTreeMap::new(),
    }
}

fn take(reader: &mut Reader) -> datagram::Datagram {
    match reader.poll_datagram(&kio::Waiter::noop(), 1000, None) {
        Poll::Ready(Ok(Some(p))) => p,
        _ => panic!("expected a fresh fragment"),
    }
}

#[test]
fn xor_probe_sends_one_distinct_check_shard_after_originals_and_preserves_short_tail() {
    let shared=kio::Shared::new(Cache::default());
    let mut reader=video_reader(shared.clone(),1);
    reader.probe=experiments::Probe::new(experiments::Policy::Xor12);
    let now=Instant::now();
    for part in 0..3 {shared.lock().push(media::Kind::Video,fragment(1,part,3,true),now);}
    for part in 0..3 {assert_eq!(take(&mut reader).timestamp.value(),65536+part);}
    let check=match reader.poll_datagram(&kio::Waiter::noop(),1060,None) {
        Poll::Ready(Ok(Some(p)))=>p,_=>panic!("missing parity")
    };
    assert_eq!(check.timestamp.value(),65536+0x8000);
    assert_eq!(&check.payload[4..9],&[0x80,0,0,3,3]);
    assert_eq!(&check.payload[17..22],&[0,3,7,7,7]);
    assert!(check.payload[22..].iter().all(|x|*x==0));
    assert_eq!(reader.sequence,4);
    assert!(reader.repair(check.timestamp.value(),1060,now).is_none());
    assert!(reader.poll_datagram(&kio::Waiter::noop(),1060,None).is_pending());
}

#[test]
fn reader_signals_evicted_fresh_fragments_but_not_repair_or_upstream_id_gaps() {
    use std::sync::atomic::Ordering::Relaxed;
    let shared = kio::Shared::new(Cache::default());
    let mut reader = video_reader(shared.clone(), 1);
    let now = Instant::now();
    shared.lock().push(media::Kind::Video, fragment(3,0,1,true), now);
    shared.lock().push(media::Kind::Video, fragment(8,0,1,false), now);
    let first=take(&mut reader);
    assert!(reader.repair(first.timestamp.value(),1000,now).is_some());
    assert_eq!(reader.pressure.sent.load(Relaxed),1);
    assert_eq!(reader.pressure.skipped.load(Relaxed),0);
    shared.lock().push(media::Kind::Video, fragment(9,0,1,true), now);
    take(&mut reader);
    assert_eq!(reader.pressure.skipped.load(Relaxed),1);
    assert_eq!(reader.pressure.sent.load(Relaxed),2);
}

#[test]
fn fragments_remain_independent_immutable_and_age_bounded() {
    let now = Instant::now();
    let a = fragment(1, 0, 267, true);
    validate(media::Kind::Video, &a, "phone").unwrap();
    let shared = kio::Shared::new(Cache::default());
    let mut fast = video_reader(shared.clone(), 1);
    let mut slow = fast.clone();
    shared.lock().push(media::Kind::Video, a.clone(), now);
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
    shared.lock().prune(now + video_age(), video_age());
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
    let mut reader = video_reader(shared.clone(), 1);
    assert!(matches!(
        reader.poll_datagram(&kio::Waiter::noop(), 999, None),
        Poll::Ready(Err(_))
    ));
    assert!(matches!(
        reader.poll_datagram(&kio::Waiter::noop(), 999, Some(65536)),
        Poll::Ready(Ok(None))
    ));
    shared.lock().closed = true;
    assert!(matches!(
        reader.poll_datagram(&kio::Waiter::noop(), 1000, None),
        Poll::Ready(Ok(None))
    ));
}

#[test]
fn video_repair_shares_original_bytes_and_keeps_each_viewers_own_budget() {
    let now = Instant::now();
    let shared = kio::Shared::new(Cache::default());
    let mut one = video_reader(shared.clone(), 1);
    let mut two = one.clone();
    let key = fragment(1, 0, 2, true);
    let delta = fragment(2, 0, 2, false);
    for p in [&key, &delta] {
        shared.lock().push(media::Kind::Video, p.clone(), now);
    }
    assert_eq!(take(&mut one), key);
    assert_eq!(take(&mut two), key);
    let id = key.timestamp.value();
    let delta_id = delta.timestamp.value();
    assert!(one.repair(delta_id, 1000, now).is_none(), "unsent fragment");
    assert!(one.repair(id, 999, now).is_none(), "shrunk MTU");
    for _ in 0..3 {
        let repair = one.repair(id, 1000, now).unwrap();
        assert_eq!(repair, key);
        assert_eq!(repair.payload.as_ptr(), key.payload.as_ptr());
    }
    assert!(one.repair(id, 1000, now).is_none(), "fourth repair");
    assert_eq!(two.repair(id, 1000, now), Some(key));
    assert_eq!(
        take(&mut one),
        delta,
        "repair does not move the fresh cursor"
    );
    assert!(one.repair(delta_id, 1000, now + video_age()).is_none(), "expired");
    assert_eq!(
        one.repair(delta_id, 1000, now + video_age() - Duration::from_millis(1)),
        Some(delta)
    );
    shared
        .lock()
        .push(media::Kind::Video, fragment(3, 0, 2, true), now);
    assert!(one.repair(delta_id, 1000, now).is_none(), "old GOP");
}

#[test]
fn repairing_one_fragment_never_allocates_in_proportion_to_its_payload() {
    let mut allocations = Vec::new();
    for (variant, packet) in [
        ("control", fragment(1, 0, 1, true)),
        ("stress", fragment(1, 0, 2, true)),
    ] {
        let now = Instant::now();
        let id = packet.timestamp.value();
        let sizing = packet.payload.len();
        let cache = kio::Shared::new(Cache::default());
        let mut viewer = video_reader(cache.clone(), 1);
        cache.lock().push(media::Kind::Video, packet, now);
        let original = take(&mut viewer);
        BYTES.set(Some(0));
        let repair = viewer.repair(id, 1000, now);
        let used = BYTES.replace(None).unwrap();
        assert_eq!(repair.unwrap().payload.as_ptr(), original.payload.as_ptr());
        allocations.push(used);
        println!(
            "UT_ALLOCATION {{\"id\":\"allocation-3\",\"test\":\"repairing_one_fragment_never_allocates_in_proportion_to_its_payload\",\"variant\":\"{variant}\",\"demand\":1,\"sizing\":{sizing},\"metric\":\"bytes\",\"observed\":{used},\"status\":\"completed\"}}"
        );
    }
    assert_eq!(allocations[0], allocations[1]);
}

#[test]
fn key_copy_repeats_a_complete_idr_once_without_rewinding_or_copying_bytes() {
    let shared = kio::Shared::new(Cache::default());
    let now = Instant::now();
    let parts = [fragment(1,1,2,true), fragment(1,0,2,true), fragment(2,0,1,false)];
    for part in &parts { shared.lock().push(media::Kind::Video,part.clone(),now); }
    let mut one = video_reader(shared.clone(),1);
    one.probe = experiments::Probe::new(experiments::Policy::KeyCopy);
    let mut two = video_reader(shared.clone(),1);
    for expected in [&parts[0],&parts[1],&parts[0],&parts[1],&parts[2]] {
        let p=take(&mut one);
        assert_eq!(&p,expected);
        assert_eq!(p.payload.as_ptr(),expected.payload.as_ptr());
    }
    assert_eq!(one.sequence,4);
    assert!(one.poll_datagram(&kio::Waiter::noop(),1000,None).is_pending());
    assert_eq!(take(&mut two),parts[0],"another viewer keeps its own original cursor");
}

#[test]
fn gate_skips_deltas_after_local_eviction_until_a_complete_new_idr() {
    let shared=kio::Shared::new(Cache::default());
    let now=Instant::now();
    let mut reader=video_reader(shared.clone(),1);
    reader.probe=experiments::Probe::new(experiments::Policy::GopGate);
    shared.lock().push(media::Kind::Video,fragment(1,0,1,true),now);
    take(&mut reader);
    shared.lock().push(media::Kind::Video,fragment(2,0,2,false),now);
    shared.lock().pop();shared.lock().pop(); // This viewer did not send the evicted delta.
    shared.lock().push(media::Kind::Video,fragment(3,0,1,false),now);
    assert!(reader.poll_datagram(&kio::Waiter::noop(),1000,None).is_pending());
    shared.lock().push(media::Kind::Video,fragment(4,0,2,true),now);
    take(&mut reader);
    shared.lock().push(media::Kind::Video,fragment(5,0,1,false),now);
    assert!(reader.poll_datagram(&kio::Waiter::noop(),1000,None).is_pending());
    shared.lock().push(media::Kind::Video,fragment(4,1,2,true),now);
    take(&mut reader);
    // A delta skipped before the key was complete is not resurrected.
    assert!(reader.poll_datagram(&kio::Waiter::noop(),1000,None).is_pending());
    shared.lock().push(media::Kind::Video,fragment(6,0,1,false),now);
    assert!(reader.poll_datagram(&kio::Waiter::noop(),1000,None).is_pending());
    shared.lock().push(media::Kind::Video,fragment(7,0,1,true),now);
    assert_eq!(take(&mut reader).timestamp.value(),7<<16);
    shared.lock().push(media::Kind::Video,fragment(8,0,1,false),now);
    assert_eq!(take(&mut reader).timestamp.value(),8<<16);
}

#[test]
fn copies_expire_without_postponing_the_next_fresh_frame() {
    let now=Instant::now();
    let mut cache=Cache::default();
    let key=fragment(1,0,1,true);
    cache.push(media::Kind::Video,key,now);
    cache.push(media::Kind::Video,fragment(2,0,1,false),now);
    let mut probe=experiments::Probe::new(experiments::Policy::KeyCopy);
    let mut cursor=1;
    assert!(!probe.take(&cache,&mut cursor,now).unwrap().1);
    let (packet,replica)=probe.take(&cache,&mut cursor,now+Duration::from_millis(160)).unwrap();
    assert!(!replica);
    assert_eq!(packet.packet.timestamp.value(),2<<16);
}

#[test]
fn oversized_idr_does_not_allocate_replica_storage() {
    for count in [50,267] {
        let now=Instant::now();
        let mut cache=Cache::default();
        for part in 0..count { cache.push(media::Kind::Video,fragment(1,part,count,true),now); }
        // Bytes' first clone may promote unique storage to a shared handle.
        // Warm that input representation before measuring replica queue allocation.
        let _shared_handles: Vec<_> = cache.queue.iter().map(|p| p.packet.clone()).collect();
        let mut probe=experiments::Probe::new(experiments::Policy::KeyCopy);
        let mut cursor=1;
        BYTES.set(Some(0));
        for _ in 0..count { assert!(!probe.take(&cache,&mut cursor,now).unwrap().1); }
        assert!(probe.take(&cache,&mut cursor,now).is_none());
        let bytes=BYTES.replace(None).unwrap();
        assert_eq!(bytes,0,"keys above the 48 KiB replica budget allocate no copy queue");
    }
}
