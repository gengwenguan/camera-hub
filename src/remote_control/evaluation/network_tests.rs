use super::*;
#[test]
fn weaknet_serialization_queue_limit_and_seed() {
    let cfg = Direction {
        delay_ms: 40,
        jitter_ms: 0,
        loss_bp: 0,
        rate_kbps: 80,
        queue_kib: 4,
    };
    let stats = Arc::new(Counts::default());
    let mut p = Pipe::new(cfg, 42, stats.clone());
    let t = Instant::now();
    for i in 0..5 {
        p.enqueue(&vec![i; 1000], t);
    }
    assert_eq!(stats.overflow.load(Relaxed), 1);
    assert!(p.pop(t + Duration::from_millis(139)).is_none());
    for i in 0..4 {
        assert_eq!(
            p.pop(t + Duration::from_millis(140 + 100 * i)).unwrap(),
            vec![i as u8; 1000]
        );
    }
    let cfg = Direction {
        loss_bp: 2500,
        jitter_ms: 20,
        rate_kbps: 0,
        ..cfg
    };
    let trace = |seed| {
        let mut p = Pipe::new(cfg, seed, Arc::default());
        p.line_free = t;
        for n in 0..128u8 {
            if p.accept(&[n]) {
                p.enqueue(&[n], t)
            }
        }
        let mut trace = vec![];
        while let Some(v) = p.queue.pop() {
            trace.push(v.0);
        }
        trace
    };
    let a = trace(42);
    assert!(a.len() > 50 && a.len() < 125);
    assert_eq!(a, trace(42));
    assert_ne!(a, trace(43));
}
