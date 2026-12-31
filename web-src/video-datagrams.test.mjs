import test from "node:test";
import assert from "node:assert/strict";
import {readVideoDatagrams} from "./video-datagrams.mjs";

function packet(id, {key = false, index = 0, count = 1} = {}) {
  const payload = new Uint8Array(index + 1 < count ? 1000 : 18);
  const head = new DataView(payload.buffer);
  head.setUint32(0, id);
  head.setUint16(4, index);
  head.setUint16(6, count);
  head.setUint8(8, Number(key));
  head.setBigUint64(9, BigInt(id));
  return {payload, timestamp: {value: id * 65536 + index}};
}

function fixture(t, options) {
  let now = 0, receive;
  t.mock.method(performance, "now", () => now);
  t.mock.timers.enable({apis: ["setTimeout"]});
  const idle = () => new Promise(setImmediate);
  const events = [];
  const done = readVideoDatagrams({
    recv: () => new Promise((resolve) => { receive = resolve; }),
    close() {},
  }, (_, id, key) => events.push({id, key}), requestKey => events.push({requestKey}), options);
  t.after(async () => {
    receive(null);
    await done;
  });
  return {
    events,
    async send(id, options) {
      receive(packet(id, options));
      await idle();
    },
    async advance(ms) {
      now += ms;
      t.mock.timers.tick(ms);
      await idle();
    },
  };
}

test("a complete IDR immediately repairs a gap left by a wholly missing frame", async (t) => {
  const f = fixture(t);
  await f.send(1, {key: true});
  await f.advance(20);
  await f.send(3, {key: true, count: 2, index: 1});
  await f.advance(20);
  await f.send(3, {key: true, count: 2});
  assert.deepEqual(f.events, [{id: 1, key: true}, {requestKey: false}, {id: 3, key: true}]);
  await f.send(2);
  await f.send(4);
  assert.deepEqual(f.events, [
    {id: 1, key: true}, {requestKey: false}, {id: 3, key: true}, {id: 4, key: false},
  ]);
});

test("a late first fragment does not extend the deadline started by a later frame", async (t) => {
  const f = fixture(t);
  await f.send(1, {key: true});
  await f.advance(20);
  await f.send(3);
  await f.advance(90);
  await f.send(2, {count: 2});
  await f.advance(9);
  assert.deepEqual(f.events, [{id: 1, key: true}]);
  await f.advance(1);
  assert.deepEqual(f.events, [{id: 1, key: true}, {requestKey: true}]);

  await f.advance(75);
  await f.send(2, {count: 2, index: 1});
  await f.send(4, {key: true});
  await f.send(5);
  assert.ok(f.events.slice(1, -2).every(event => event.requestKey === true));
  assert.deepEqual(f.events.slice(-2), [{id: 4, key: true}, {id: 5, key: false}]);
});

test("repair assembles a delta completed just before the 350 ms gap deadline", async (t) => {
  const f = fixture(t, {repair: true});
  await f.send(1, {key: true});
  await f.send(2, {count: 2});
  await f.send(3);
  await f.advance(349);
  assert.deepEqual(f.events, [{id: 1, key: true}]);
  await f.send(2, {count: 2, index: 1});
  assert.deepEqual(f.events, [{id: 1, key: true}, {id: 2, key: false}, {id: 3, key: false}]);
});

test("a short burst of future frames does not cancel an unexpired repair", async (t) => {
  const f = fixture(t, {repair: true});
  await f.send(1, {key: true});
  await f.send(2, {count: 2});
  // 60 fps or a reordered burst can deliver eight future frames within 140 ms.
  for (let id = 3; id <= 10; id++) {
    await f.advance(17);
    await f.send(id);
  }
  await f.advance(14);
  await f.send(2, {count: 2, index: 1});
  assert.deepEqual(f.events, Array.from({length: 10}, (_, i) => ({id: i + 1, key: i === 0})));
});

test("more buffered frames never extend the 350 ms repair deadline", async (t) => {
  const f = fixture(t, {repair: true});
  await f.send(1, {key: true});
  await f.send(2, {count: 2});
  for (let id = 3; id <= 12; id++) {
    await f.advance(15);
    await f.send(id);
  }
  await f.advance(199);
  assert.deepEqual(f.events, [{id: 1, key: true}]);
  await f.advance(1);
  assert.ok(f.events.some(event => event.requestKey === true));
  await f.send(2, {count: 2, index: 1});
  assert.ok(!f.events.some(event => event.id === 2));
  await f.send(13, {key: true});
  assert.deepEqual(f.events.at(-1), {id: 13, key: true});
});

test("frame-count overflow remains bounded and a new key restores decoding", async (t) => {
  const f = fixture(t, {repair: true});
  await f.send(1, {key: true});
  await f.send(2, {count: 2});
  for (let id = 3; id <= 18; id++) await f.send(id);
  assert.ok(f.events.some(event => event.requestKey === true));
  await f.send(2, {count: 2, index: 1});
  assert.ok(!f.events.some(event => event.id === 2));
  await f.send(19, {key: true});
  await f.send(20);
  assert.deepEqual(f.events.slice(-2), [{id: 19, key: true}, {id: 20, key: false}]);
});

test("repair stops waiting for an incomplete IDR at 350 ms even after a duplicate", async (t) => {
  const f = fixture(t, {repair: true});
  await f.send(1, {key: true, count: 2});
  await f.advance(300);
  await f.send(1, {key: true, count: 2});
  await f.advance(49);
  assert.deepEqual(f.events, []);
  await f.advance(1);
  await f.send(1, {key: true, count: 2, index: 1});
  await f.send(2, {key: true});
  assert.deepEqual(f.events, [{requestKey: true}, {id: 2, key: true}]);
});
