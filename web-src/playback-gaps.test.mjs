import test from "node:test";
import assert from "node:assert/strict";
import {drawGapMetrics} from "./static/phone-stream.js";

test("200 ms exactly is not a freeze; 201 ms contributes its entire duration", () => {
    assert.deepEqual(drawGapMetrics([200, 401, 601], 802), {
        stallThresholdMs: 200, stalls: 2, stallMs: 402, longestGapMs: 201,
    });
});
test("edges count even when no frame was ever drawn; zero sample time has no stall", () => {
    assert.deepEqual(drawGapMetrics([], 1000), {stallThresholdMs:200,stalls:1,stallMs:1000,longestGapMs:1000});
    assert.deepEqual(drawGapMetrics([], 0), {stallThresholdMs:200,stalls:0,stallMs:0,longestGapMs:0});
    assert.deepEqual(drawGapMetrics([201,234], 534), {stallThresholdMs:200,stalls:2,stallMs:501,longestGapMs:300});
});
