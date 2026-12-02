#!/usr/bin/env python3
"""Test XDNS FinalMask JSON format (对象格式, xray-core >= v26.10.21)"""
import json
import subprocess
import sys
import uuid
import os

PASS = 0
FAIL = 1


def generate_config(masks):
    return {
        "inbounds": [{
            "listen": "0.0.0.0",
            "port": 53,
            "protocol": "vless",
            "settings": {
                "clients": [{"id": str(uuid.uuid4())}],
                "decryption": "none"
            },
            "streamSettings": {
                "network": "kcp",
                "security": "none",
                "finalmask": {"udp": masks},
                "kcpSettings": {
                    "mtu": 900, "tti": 200,
                    "uplinkCapacity": 5, "downlinkCapacity": 20
                }
            }
        }]
    }


# 规范 §6.1：domains/resolvers 为对象数组；§6.3：五种解析器预设
# 多域名（26.11.9 实测通过）：一个 domains 条目的 names[] 可承载多个域名
DOMAINS = [{"names": ["t.example.com", "t2.example.org"], "types": [16], "edns0": 1232}]

RESOLVERS = {
    "udp": {"addrs": ["udp://1.1.1.1:53"]},
    "doh2": {
        "addrs": ["https://dns.google/dns-query"],
        "worker": 32,
        "tlsConfig": {"serverName": "dns.google"},
    },
    "doh3": {
        "addrs": ["https://dns.google/dns-query"],
        "worker": 32,
        "tlsConfig": {"serverName": "dns.google", "alpn": ["h3"]},
        "quicConfig": {},
    },
    # 国内 DoH 只出 h2（h3 未实测）：无 alpn / 无 quicConfig
    "doh_ali": {
        "addrs": ["https://dns.alidns.com/dns-query"],
        "worker": 32,
        "tlsConfig": {"serverName": "dns.alidns.com"},
    },
    "doh_pub": {
        "addrs": ["https://doh.pub/dns-query"],
        "worker": 32,
        "tlsConfig": {"serverName": "doh.pub"},
    },
}


def build_masks(resolver):
    return [{
        "type": "xdns",
        "settings": {
            "domains": DOMAINS,
            "resolvers": [RESOLVERS[resolver]],
            "extraPoll": 1,
        },
    }]


MASKS = {name: build_masks(name) for name in RESOLVERS}


def test_mask(name, masks):
    config = generate_config(masks)
    config_path = f"/tmp/xdns_test_{name}.json"
    with open(config_path, "w") as f:
        json.dump(config, f, indent=2)

    result = subprocess.run(
        ["xray", "convert", "pb", "-outpbfile", "/dev/null", config_path],
        capture_output=True, text=True, timeout=10
    )

    if result.returncode == 0:
        print(f"  ✓ {name}: accepted")
        return PASS
    else:
        err = result.stderr.strip().split("\n")[-1][:150] if result.stderr else ""
        print(f"  ✗ {name}: REJECTED - {err}")
        return FAIL


def main():
    xray_path = subprocess.run(["which", "xray"], capture_output=True, text=True).stdout.strip()
    if not xray_path:
        print("xray not found in PATH. Aborting.")
        return

    version = subprocess.run(["xray", "version"], capture_output=True, text=True).stdout.strip().split("\n")[0]
    print(f"Xray: {version}")
    print(f"Path: {xray_path}")
    print(f"Worktree: {os.getcwd()}")
    print()

    total = 0
    passed = 0
    for name, masks in MASKS.items():
        total += 1
        if test_mask(name, masks) == PASS:
            passed += 1

    print(f"\n{'='*40}")
    print(f"Result: {passed}/{total} passed")
    if passed == total:
        print("All XDNS resolvers validated successfully!")
        sys.exit(0)
    else:
        print("Some tests failed!")
        sys.exit(1)


if __name__ == "__main__":
    main()
