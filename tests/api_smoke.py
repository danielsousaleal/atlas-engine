#!/usr/bin/env python3
import json
import sys
import urllib.request
import urllib.error

BASE = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:9080"


def call(method, path, body=None, headers=None):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(BASE + path, data=data, method=method)
    if body is not None:
        req.add_header("Content-Type", "application/json")
    for k, v in (headers or {}).items():
        req.add_header(k, v)
    try:
        with urllib.request.urlopen(req, timeout=10) as resp:
            return resp.status, json.loads(resp.read().decode())
    except urllib.error.HTTPError as e:
        raw = e.read().decode()
        try:
            parsed = json.loads(raw)
        except Exception:
            parsed = {"raw": raw}
        return e.code, parsed


def expect(status, got, label):
    if status != got:
        raise AssertionError(f"{label}: expected status {status}, got {got}")


def main():
    st, health = call("GET", "/health")
    expect(200, st, "health")
    assert health["status"] == "ok", health

    st, m = call("GET", "/metrics")
    expect(200, st, "metrics")
    for key in ["latency_ms", "ops_per_second", "vms", "hosts", "fragmentation",
                "utilization", "pending_reservations", "migrations",
                "rejected_operations", "failures", "recoveries"]:
        assert key in m, f"missing metric {key}"
    assert "p50" in m["latency_ms"] and "p95" in m["latency_ms"] and "p99" in m["latency_ms"]

    st, h1 = call("POST", "/hosts", {"threads": 32, "ram_mb": 131072,
                                     "storage_gb": 4000, "net_mbps": 25000})
    expect(201, st, "post host 1")
    st, h2 = call("POST", "/hosts", {"threads": 32, "ram_mb": 131072,
                                     "storage_gb": 4000, "net_mbps": 25000})
    expect(201, st, "post host 2")
    host1 = h1["host"]["id"]
    host2 = h2["host"]["id"]

    st, hs = call("GET", "/hosts")
    expect(200, st, "get hosts")
    assert hs["count"] == 2

    idem = {"X-Idempotency-Key": "smoke-vm-1"}
    vm_body = {"tenant": "acme", "vcpu": 4, "ram_mb": 16384, "priority": 2,
               "host_id": host1}
    st, vm1 = call("POST", "/vms", vm_body, idem)
    expect(201, st, "post vm 1")
    vm1_id = vm1["vm"]["id"]
    st, vm1_replay = call("POST", "/vms", vm_body, idem)
    expect(200, st, "idempotent replay")
    assert vm1_replay["replayed"] is True
    assert vm1_replay["vm"]["id"] == vm1_id

    st, vm2 = call("POST", "/vms", {"tenant": "acme", "vcpu": 4, "ram_mb": 16384,
                                    "host_id": host2})
    expect(201, st, "post vm 2")
    vm2_id = vm2["vm"]["id"]

    st, vms = call("GET", "/vms")
    expect(200, st, "get vms")
    assert vms["count"] == 2

    st, mig = call("POST", f"/vms/{vm1_id}/migrate", {"to_host_id": host2})
    expect(200, st, "migrate")
    assert mig["vm"]["host_id"] == host2

    st, fault = call("POST", f"/vms/{vm2_id}/migrate",
                     {"to_host_id": host1, "inject_fault": "reserve"})
    expect(500, st, "fault migration")
    assert fault["error"] == "fault_injected"
    st, vm2_now = call("GET", f"/vms/{vm2_id}")
    expect(200, st, "get vm2 after fault")
    assert vm2_now["vm"]["host_id"] == host2

    st, opt = call("POST", "/cluster/optimize",
                   {"strategy": "ffd", "seed": 1})
    expect(200, st, "optimize")
    assert len(opt["plan"]) == 2
    assert "metrics" in opt and "blood" in opt
    assert opt["blood"] is None or opt["blood"]["ok"] is True

    st, val = call("POST", "/cluster/validate", {})
    expect(200, st, "validate")
    assert val["ok"] is True, val
    if val.get("op") == "validate":
        assert val["checks"] > 0

    st, snap = call("POST", "/cluster/snapshot", {})
    expect(200, st, "snapshot")
    assert snap["snapshot"]["size"] > 0

    st, ev = call("GET", "/events?limit=20")
    expect(200, st, "events")
    assert ev["count"] >= 5 and ev["total"] >= ev["count"]

    st, del1 = call("DELETE", f"/vms/{vm1_id}")
    expect(200, st, "delete vm1")
    assert del1["deleted"] is True
    st, del2 = call("DELETE", f"/vms/{vm1_id}")
    expect(200, st, "delete vm1 idempotent")
    assert del2["deleted"] is False

    st, res = call("POST", "/reservations",
                   {"host_id": host1, "vcpu": 2, "ram_mb": 8192, "ttl_ms": 5000})
    expect(201, st, "reserve")
    rid = res["reservation"]["id"]
    st, rl = call("DELETE", f"/reservations/{rid}")
    expect(200, st, "release reservation")
    assert rl["released"] is True

    st, q = call("POST", "/quotas", {"tenant": "acme", "max_vms": 5, "max_vcpu": 64,
                                     "max_ram_mb": 524288, "max_storage_gb": 20000,
                                     "max_gpu": 4})
    expect(201, st, "quota")

    st, m2 = call("GET", "/metrics")
    expect(200, st, "metrics final")
    assert m2["requests_total"] >= 15
    assert m2["latency_ms"]["p50"] >= 0
    assert m2["ops_per_second"] > 0
    print("smoke checks passed:", m2["vms"], "vm(s),", m2["requests_total"], "requests")


if __name__ == "__main__":
    main()
