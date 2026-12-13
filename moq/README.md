# Remote-control Datagram dependencies

Run `python3 moq/prepare-deps.py` before Cargo; Android's build invokes it automatically.
The script verifies published crate archives using pinned SHA-256 values and
applies patches into ignored `.deps/`. It never modifies the Cargo registry.
No adjacent repository or private Git checkout is required.

`kuic.patch`, `moq-net.patch` and `moq-tokio.patch` are copied from
`gengwenguan/ai-control-agent` commit `2a8f40c`: native lazy source callbacks,
connection-wide source ranks and optional loss feedback. The Hub registers
audio rank 90 / video rank 32, with repair disabled. All patches retain the
upstream MIT / Apache-2.0 licenses and original archive manifests.

`lazy-source-readiness.patch` follows `kuic.patch` in both repositories. It permits
an ACK-only packet when a scheduled source was actually polled but declined to
produce data, without weakening the ordinary stream sendability assertion.
The regression fixture exercises an empty source with pending ACKs.

`relay-ingress.patch` adds an application-only receive-buffer reservation on
`datagram::Consumer`. It raises the channel's shared buffer, never lowers it,
and is capped at 1024 packets / 1 MiB. The Hub reserves 512 packets / 512 KiB
for incoming video. It does not change the default of 64 packets / 64 KiB,
derive sizes from remote metadata, or reserve memory before packets arrive.
This burst queue is separate from the room's age-bounded relay cache.

Only the 0.22.0 MoQ crates and kuic 0.1.1 are patched. The older camera player
MoQ stack and its existing `vendor/moq-native` patch remain unchanged.

Validation: `cargo +1.95.0 test --locked --features remote-control --bin camera-hub
-- remote_control`. The ignored real Chromium packet test additionally needs
`CAMERA_HUB_BROWSER_PYTHON` pointing at Python with Playwright and local Chrome.
