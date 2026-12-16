"""Fixed-origin last-hop workloads. Line capacity is decimal kb/s; queues exclude propagation.

Sources/units and the distinction between standards, adaptations and field traces
are documented in README.md. Only byte counts and intervals from the public trace.
"""

import heapq
import random
from collections import deque
from dataclasses import asdict, dataclass, replace
from math import inf


@dataclass(frozen=True)
class Link:
    rate: int = 6000
    delay: int = 50
    queue_ms: int = 300
    loss: float = 0
    model: str = "iid"
    pdv: str = "none"
    steps: tuple = ()


# Riiser et al., bus.ljansbakken-oslo/report.2010-09-28_1407CEST.log, rows 1–20
BUS = (
    (288648, 1008),
    (171588, 1010),
    (365824, 1001),
    (326952, 1009),
    (302896, 1010),
    (224920, 1010),
    (284544, 1010),
    (275536, 1010),
    (315208, 1002),
    (309736, 1008),
    (279072, 1009),
    (268696, 1001),
    (360352, 1010),
    (281008, 1020),
    (317376, 1001),
    (235864, 1008),
    (247608, 1001),
    (406864, 1010),
    (406864, 1001),
    (427384, 1009),
)


def trace_steps():
    start = 0
    out = []
    for size, elapsed in BUS:
        out.append((start / 1000, size * 8 / elapsed))
        start += elapsed
    return tuple(out)


reverse = Link(rate=1500)
normal = Link()
unshaped = Link(rate=0, delay=0)
CASES = {
    "clean": (unshaped, unshaped),
    "rtt100": (reverse, normal),
    "rtt300": (replace(reverse, delay=150), replace(normal, delay=150)),
    "iid1": (reverse, replace(normal, loss=0.01)),
    "iid5": (reverse, replace(normal, loss=0.05)),
    "burst1": (reverse, replace(normal, loss=0.01, model="burst5")),
    "pdv_ordered": (reverse, replace(normal, pdv="ordered")),
    "pdv_reorder": (reverse, replace(normal, pdv="reorder")),
    "ack_constrained": (Link(rate=64, delay=150, loss=0.01, queue_ms=70), normal),
    "short_queue": (reverse, Link(rate=1200, queue_ms=70)),
    "deep_queue": (reverse, Link(rate=1200, queue_ms=1000)),
    "capacity_step": (
        reverse,
        Link(rate=2000, steps=((0, 2000), (4, 5000), (6, 1200), (8, 2000))),
    ),
    "handover": (
        replace(reverse, steps=((0, 1500), (6, 0), (6.5, 1500))),
        replace(normal, steps=((0, 6000), (6, 0), (6.5, 6000))),
    ),
    "oslo_bus": (reverse, replace(normal, steps=trace_steps())),
}
LONG_STEP = (
    reverse,
    Link(rate=2000, steps=((0, 2000), (40, 5000), (60, 1200), (80, 2000))),
)


class ProfilePipe:
    """Implements the Pipe interface used by last_hop.Flow. No packet payload inspection."""

    def __init__(self, cfg, seed, zero):
        self.cfg = cfg
        self.zero = zero
        self.rng = random.Random(seed)
        self.bad = False
        self.q = []
        self.bytes = self.i = 0
        self.free = self.last_due = zero
        self.prev_serial = 0
        self.serial = deque()
        self.queued = self.run = 0
        self.stats = dict(
            received=0,
            receivedBytes=0,
            randomDrop=0,
            queueDrop=0,
            forwarded=0,
            forwardedBytes=0,
            longestRandomDropRun=0,
            reordered=0,
            peakQueueBytes=0,
        )

    def _rate(self, t):
        rate = self.cfg.rate
        for onset, value in self.cfg.steps:
            if self.zero + onset > t:
                return rate, self.zero + onset
            rate = value
        return rate, inf

    def _wire_end(self, start, n):
        if not self.cfg.rate and not self.cfg.steps:
            return start
        bits = n * 8
        while bits > 0:
            rate, change = self._rate(start)
            if rate:
                done = start + bits / (rate * 1000)
                if done <= change:
                    return done
                bits -= (change - start) * rate * 1000
            start = change
        return start

    def push(self, t, p):
        s = self.stats
        # Coordination arms the pipe ahead of the source epoch. Do not queue a
        # pre-roll ACK behind the future epoch or charge it to the measurement.
        if t < self.zero:
            s["received"] += 1
            s["receivedBytes"] += len(p)
            s["preSourceUnshaped"] = s.get("preSourceUnshaped", 0) + 1
            self.i += 1
            heapq.heappush(self.q, (t, self.i, p))
            self.bytes += len(p)
            return
        s["received"] += 1
        s["receivedBytes"] += len(p)
        if self.cfg.model == "burst5":
            # Two-state special case of GE: all bad-state packets lost; mean burst=5.
            # p/(p+q)=1%, q=0.2. Start in the good state on each new connection.
            self.bad = (
                self.rng.random() >= 0.2
                if self.bad
                else self.rng.random() < 0.2 * 0.01 / 0.99
            )
            lost = self.bad
        else:
            lost = self.rng.random() < self.cfg.loss
        if lost:
            self.run += 1
            s["randomDrop"] += 1
            s["longestRandomDropRun"] = max(s["longestRandomDropRun"], self.run)
            return
        self.run = 0
        while self.serial and self.serial[0][0] <= t:
            self.queued -= self.serial.popleft()[1]
        rate, _ = self._rate(t)
        # During handover use the configured queue capacity, not a zero-byte queue.
        budget = (
            max(1500, (rate or self.cfg.rate) * self.cfg.queue_ms / 8)
            if self.cfg.rate
            else 1_048_576
        )
        if self.queued + len(p) > budget or len(self.q) >= 4096:
            s["queueDrop"] += 1
            return
        begin = max(t, self.free)
        self.free = self._wire_end(begin, len(p))
        self.serial.append((self.free, len(p)))
        self.queued += len(p)
        s["peakQueueBytes"] = max(s["peakQueueBytes"], self.queued)
        jitter = (
            max(-15, min(15, self.rng.gauss(0, 5))) if self.cfg.pdv != "none" else 0
        )
        due = self.free + max(0, self.cfg.delay + jitter) / 1000
        if self.cfg.pdv == "ordered":
            due = max(due, self.last_due + self.prev_serial)
            self.prev_serial = len(p) * 8 / (self.cfg.rate * 1000)
        if due < self.last_due:
            s["reordered"] += 1
        self.last_due = max(self.last_due, due)
        self.i += 1
        heapq.heappush(self.q, (due, self.i, p))
        self.bytes += len(p)


def describe():
    return {
        k: [asdict(v) for v in pair]
        for k, pair in {**CASES, "long_step": LONG_STEP}.items()
    }
