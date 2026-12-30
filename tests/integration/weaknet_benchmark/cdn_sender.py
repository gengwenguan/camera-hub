"""Run sender-policy ablations with a fresh publisher and Hub for every trial.

Policies are test-only CDN_FIXED_POLICY hooks; the installed Hub is never used.
All incomplete runs stay in ledger.jsonl. No quality-based retries or merging.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

import run as bench
import cdn_profiles


def main(args):
    os.umask(0o077)
    if "both350" in args.modes and not args.receiver350_bundle:
        raise ValueError("both350 requires --receiver350-bundle")
    if "xor12" in args.modes and not args.xor_bundle:
        raise ValueError("xor12 requires the matching --xor-bundle")
    if args.receiver350_bundle:
        args.receiver350_bundle = args.receiver350_bundle.resolve(strict=True)
    args.output.mkdir(parents=True, exist_ok=True)
    if (args.output / "ledger.jsonl").exists():
        raise FileExistsError("use a new output directory")
    program = Path(__file__).with_name("cdn_fixed.py")
    source_hash = json.loads((args.clip_dir / "source-manifest.json").read_text())["sha256"]
    identity = {
        "schemaVersion": 1, "sourceSha256": source_hash, "cases": args.cases,
        "seeds": args.seeds, "modes": args.modes, "isolation": "fresh Hub and publisher per trial",
        "publisherBinarySha256": (hashlib.sha256(args.publisher_bin.read_bytes()).hexdigest()
                                  if args.publisher_bin else None),
        "hubTestBinarySha256": (hashlib.sha256(args.hub_test_bin.read_bytes()).hexdigest()
                                if args.hub_test_bin else None),
        "receiver350Sha256": (hashlib.sha256(args.receiver350_bundle.read_bytes()).hexdigest()
                              if args.receiver350_bundle else None),
        "xorReceiverSha256": hashlib.sha256(args.xor_bundle.read_bytes()).hexdigest() if args.xor_bundle else None,
        "sourceFiles": {str(p.relative_to(program.parents[3])): hashlib.sha256(p.read_bytes()).hexdigest()
                        for p in [program, Path(__file__), program.parents[3] / "src/remote_control/datagrams.rs",
                                  program.parents[3] / "src/remote_control/datagrams_experiments.rs",
                                  program.parents[3] / "src/remote_control/datagrams_xor_probe.rs",
                                  program.parents[3] / "src/remote_control/datagrams_budget_probe.rs",
                                  program.with_name("xor-probe.mjs"),
                                  program.parents[3] / "web-src/video-datagrams.mjs",
                                  program.parents[3] / "web/generated/relay-moq.js"]},
    }
    (args.output / "experiment.json").write_text(json.dumps(identity, indent=2))
    for case, seed, mode in bench.schedule(args.cases, args.seeds, args.modes):
        directory = args.output / f"{case}-{seed}-{mode}"
        directory.mkdir()
        protocol = "stream" if mode == "stream" else "datagram"
        policy = "baseline" if mode in ("stream", "sender350", "both350") else mode
        age = 350 if mode in ("sender350", "both350") else 200
        command = [
            sys.executable, str(program), "--agent-root", str(args.agent_root),
            "--clip-dir", str(args.clip_dir), "--output", str(directory),
            "--cases", case, "--seeds", str(seed), "--protocols", protocol,
            "--continue-on-error",
        ]
        if args.chrome:
            command.extend(["--chrome", args.chrome])
        if args.publisher_bin:
            command.extend(["--publisher-bin", str(args.publisher_bin.resolve(strict=True))])
        if args.hub_test_bin:
            command.extend(["--hub-test-bin", str(args.hub_test_bin.resolve(strict=True))])
        if mode == "both350":
            command.extend(["--receiver-bundle", str(args.receiver350_bundle)])
        elif mode == "xor12":
            command.extend(["--receiver-bundle", str(args.xor_bundle.resolve(strict=True))])
        with (directory / "runner.log").open("w") as log:
            result = subprocess.run(command, env=dict(os.environ, CDN_FIXED_POLICY=policy,
                                                     CDN_FIXED_AGE_MS=str(age)),
                                    stdout=log, stderr=subprocess.STDOUT)
        entry = dict(case=case, seed=seed, mode=mode, exitCode=result.returncode, completed=False,
                     relayAgeMs=age, receiverAgeMs=350 if mode == "both350" else 200)
        output = directory / f"{case}-{seed}-{protocol}.json"
        if output.exists():
            value = json.loads(output.read_text())
            assert value["protocol"] == protocol and value["relayPolicy"] == policy
            assert value["relayAgeMs"] == age
            if mode == "both350":
                assert value["receiverSha256"] == identity["receiver350Sha256"]
            elif mode == "xor12":
                assert value["receiverSha256"] == identity["xorReceiverSha256"]
                entry["xorStats"] = value.get("xorStats")
            assert value["accepted"] == value["sourceFrames"] and not value["httpsFallback"]
            entry.update(completed=True, result=str(output.relative_to(args.output)))
            for key in ["fps","timely","p95","stallMs","clock","sourceHash"]:
                entry[key] = value[key]
            entry["freshTimePercent"] = (value["latencyMetrics"] or {}).get("freshTimePercent")
            entry["downstreamBytes"] = value["counts"][1]["receivedBytes"]
        failures = directory / "excluded.jsonl"
        if failures.exists():
            entry["failures"] = [json.loads(line) for line in failures.read_text().splitlines()]
        if protocol == "datagram" and entry["completed"]:
            assert f"CDN_SENDER_AGE_MS {age}" in (directory / "hub.log").read_text()
        if policy != "baseline":
            log = (directory / "hub.log").read_text()
            matches = re.findall(r"CDN_SENDER_PROBE (\w+) original=(\d+) replicas=(\d+) abandoned=(\d+)", log)
            entry["probe"] = [dict(policy=p,original=int(a),replicas=int(b),abandoned=int(c)) for p,a,b,c in matches]
            if entry["completed"]:
                assert matches, "candidate did not exercise the real sender hook"
        with (args.output / "ledger.jsonl").open("a") as out:
            out.write(json.dumps(entry) + "\n")
        print(json.dumps(entry), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--agent-root", type=Path, required=True)
    parser.add_argument("--clip-dir", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--cases", nargs="+", choices=[*cdn_profiles.CASES,"up_iid1","both_iid1"], default=["clean","burst1","iid5","short_queue"])
    parser.add_argument("--seeds", nargs="+", type=int, default=[907])
    parser.add_argument("--modes", nargs="+", choices=["stream","baseline","key-copy","gop-gate","guarded-copy","sender350","both350","xor12","budget-gate"],
                        default=["baseline","key-copy","gop-gate","guarded-copy"])
    parser.add_argument("--receiver350-bundle", type=Path)
    parser.add_argument("--xor-bundle", type=Path)
    parser.add_argument("--chrome")
    parser.add_argument("--publisher-bin", type=Path)
    parser.add_argument("--hub-test-bin", type=Path)
    main(parser.parse_args())
