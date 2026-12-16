//! UDP payloads remain opaque. Each external tuple has a different loopback
//! socket, allowing the authenticated MoQT listener to identify its exact flow.
use super::*;
use rand::{RngCore, SeedableRng, rngs::StdRng};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use tokio::net::UdpSocket;
use tokio::task::JoinSet;

const MAX_PEERS: usize = 16;
const MAX_PACKET: usize = 65_535;
const MAX_PACKETS: usize = 512;

pub(super) type Gate = watch::Sender<Option<Arc<Settings>>>;
pub(super) struct Settings {
    pub directions: [Direction; 2],
    pub seed: u64,
    pub stats: [Arc<Counts>; 2],
}

struct Pipe {
    cfg: Direction,
    rng: StdRng,
    stats: Arc<Counts>,
    queue: BinaryHeap<Reverse<(Instant, u64, Vec<u8>)>>,
    bytes: usize,
    serial: u64,
    line_free: Instant,
}

impl Pipe {
    fn new(cfg: Direction, seed: u64, stats: Arc<Counts>) -> Self {
        Self {
            cfg,
            rng: StdRng::seed_from_u64(seed),
            stats,
            queue: BinaryHeap::new(),
            bytes: 0,
            serial: 0,
            line_free: Instant::now(),
        }
    }
    fn accept(&mut self, packet: &[u8]) -> bool {
        self.stats.received.fetch_add(1, Relaxed);
        self.stats.bytes.fetch_add(packet.len() as u64, Relaxed);
        if self.rng.next_u32() as u64 * 10_000 >> 32 < u64::from(self.cfg.loss_bp) {
            self.stats.lost.fetch_add(1, Relaxed);
            return false;
        }
        true
    }
    fn enqueue(&mut self, packet: &[u8], now: Instant) {
        if self.bytes + packet.len() > self.cfg.queue_kib as usize * 1024
            || self.queue.len() >= MAX_PACKETS
        {
            self.stats.overflow.fetch_add(1, Relaxed);
            return;
        }
        let us = |ms: u16| u64::from(ms) * 1000;
        let jitter = us(self.cfg.jitter_ms);
        let variation = self.rng.next_u64() % (2 * jitter + 1);
        let propagation = (us(self.cfg.delay_ms) + variation).saturating_sub(jitter);
        let tx_us = if self.cfg.rate_kbps == 0 {
            0
        } else {
            (packet.len() as u64 * 8_000).div_ceil(u64::from(self.cfg.rate_kbps))
        };
        self.line_free = now.max(self.line_free) + Duration::from_micros(tx_us);
        let due = self.line_free + Duration::from_micros(propagation);
        self.serial += 1;
        self.queue
            .push(Reverse((due, self.serial, packet.to_vec())));
        self.bytes += packet.len();
    }
    fn deadline(&self) -> Option<Instant> {
        self.queue.peek().map(|x| x.0.0)
    }
    fn pop(&mut self, now: Instant) -> Option<Vec<u8>> {
        if self.deadline()? > now {
            return None;
        }
        let Reverse((_, _, data)) = self.queue.pop()?;
        self.bytes -= data.len();
        Some(data)
    }
}

async fn send(
    front: &UdpSocket,
    back: &UdpSocket,
    addr: SocketAddr,
    dir: usize,
    data: &[u8],
) -> std::io::Result<()> {
    if dir == 0 {
        back.send(data).await?;
    } else {
        front.send_to(data, addr).await?;
    }
    Ok(())
}

async fn flow(
    front: Arc<UdpSocket>,
    back: UdpSocket,
    addr: SocketAddr,
    mut input: mpsc::Receiver<Vec<u8>>,
    mut gate: watch::Receiver<Option<Arc<Settings>>>,
    core: Core,
    local: SocketAddr,
) -> std::io::Result<()> {
    let mut buf = vec![0; MAX_PACKET];
    let mut pipes: Option<[Pipe; 2]> = None;
    let mut idle = Instant::now() + Duration::from_secs(15);
    let mut check_binding = idle;
    loop {
        let next = pipes
            .as_ref()
            .and_then(|p| p.iter().filter_map(Pipe::deadline).min());
        let (dir, packet) = tokio::select! {
            biased;
            changed=gate.changed()=> {
                if changed.is_err(){return Ok(())}
                // Never deliver a previous run's delayed packets into a new run.
                pipes=gate.borrow_and_update().as_ref().map(|s| std::array::from_fn(|i|
                    Pipe::new(s.directions[i], s.seed ^ (i as u64), s.stats[i].clone())));
                continue
            }
            _=tokio::time::sleep_until(next.unwrap_or(idle).min(idle).min(check_binding))=>{
                let now=Instant::now();
                if now>=idle { return Ok(()) }
                if now>=check_binding {
                    if !core.lock().unwrap().bindings.contains_key(&local){return Ok(())}
                    check_binding=now+Duration::from_secs(15);
                }
                if let Some(pipes)=&mut pipes {
                    for (i,p) in pipes.iter_mut().enumerate() {
                        for _ in 0..32 {
                            let Some(packet)=p.pop(now) else { break };
                            send(&front,&back,addr,i,&packet).await?;
                            p.stats.sent.fetch_add(1,Relaxed);
                        }
                    }
                }
                continue
            }
            packet=async{
                // Do not starve reverse ACKs behind a continuously readable forward socket.
                tokio::select!{
                    packet=input.recv()=>Ok(packet.map(|p|(0,p))),
                    n=back.recv(&mut buf)=>n.map(|n|Some((1,buf[..n].to_vec()))),
                }
            }=>match packet? {Some(p)=>p,None=>return Ok(())},
        };
        idle = Instant::now() + Duration::from_secs(30);
        if let Some(pipes) = &mut pipes {
            let p = &mut pipes[dir];
            if !p.accept(&packet) {
                continue;
            }
            if p.cfg.delay_ms == 0 && p.cfg.jitter_ms == 0 && p.cfg.rate_kbps == 0 {
                // Baselines must not pay the timer wheel's minimum wakeup delay per packet.
                send(&front, &back, addr, dir, &packet).await?;
                p.stats.sent.fetch_add(1, Relaxed);
            } else {
                p.enqueue(&packet, Instant::now());
            }
        } else {
            send(&front, &back, addr, dir, &packet).await?;
        }
    }
}

pub(super) async fn serve(front: UdpSocket, target: SocketAddr, core: Core) {
    let front = Arc::new(front);
    let mut clients = HashMap::<SocketAddr, (mpsc::Sender<Vec<u8>>, Gate)>::new();
    let mut workers = JoinSet::new();
    let mut buf = vec![0; MAX_PACKET];
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            biased;
            _=tick.tick()=>core.lock().unwrap().expire(),
            result=workers.join_next(), if !workers.is_empty()=>{
                if let Some(Ok((peer,local)))=result {
                    clients.remove(&peer);
                    let mut state=core.lock().unwrap();
                    state.remove_flow(local);
                }
            }
            result=front.recv_from(&mut buf)=>{
                let Ok((n,peer))=result else {break};
                if !clients.contains_key(&peer) {
                    // Only a QUIC long-header Initial can create a flow.
                    if clients.len()>=MAX_PEERS || n<1200 {continue}
                    let version=u32::from_be_bytes(buf[1..5].try_into().unwrap());
                    if !matches!((version,buf[0]&0xf0),(1,0xc0)|(0x6b3343cf,0xd0)){continue}
                    let Ok(back)=UdpSocket::bind(SocketAddr::new(target.ip(),0)).await else {continue};
                    if back.connect(target).await.is_err(){continue}
                    let Ok(local)=back.local_addr().map(super::canonical) else {continue};
                    let (tx,rx)=mpsc::channel(64);
                    let (gate,settings)=watch::channel(None);
                    core.lock().unwrap().flows.insert(local,gate.clone());
                    clients.insert(peer,(tx,gate));
                    let front=front.clone();
                    let state=core.clone();
                    workers.spawn(async move {let _=flow(front,back,peer,rx,settings,state,local).await; (peer,local)});
                }
                let (tx,gate)=&clients[&peer];
                if let Ok(permit)=tx.try_reserve(){ permit.send(buf[..n].to_vec()); }
                else if let Some(s)=gate.borrow().as_ref(){
                    s.stats[0].ingress_full.fetch_add(1,Relaxed);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "network_tests.rs"]
mod tests;
