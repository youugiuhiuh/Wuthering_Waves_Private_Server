# WWPS Control Stack

[![License: MITNC-1.1](https://img.shields.io/badge/License-MITNC--1.1-red.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Linux%20amd64%20%7C%20arm64-blue)](#quick-start)
[![Status](https://img.shields.io/badge/Status-Experimental-orange)](#disclaimer)

## Overview

This is the control plane used to deploy, initialize, update, and operate the WWPS environment on Linux VPS hosts.

An experimental self-hosted server emulator project for Wuthering Waves, focused on quick deployment, simple management, and stable runtime behavior on Linux VPS environments.

## Features

- One-command bootstrap installer
- Remote management workflow after deployment
- User profile and runtime configuration management
- Deployment asset rotation and maintenance utilities
- Network tuning and recovery helpers
- Suitable for lightweight VPS environments

## Components

- `rust/aegis`: Telegram-based management bot
- `go/installer`: bootstrap installer and update entrypoint
- `rust/version-sync`: release/version synchronization helper
- `sni_tester`: standalone SNI and connectivity testing utility

> **Naming note:** deployed binaries are renamed — `wwps-core` is Xray-core and `wwps-box` is Sing-box. The mapping is documented in the module comment of `rust/aegis/src/core/paths.rs`.

## Quick Start

Recommended environment:

- Ubuntu 20.04+
- Debian 10+
- `amd64` (x86-64) or `arm64` (aarch64) Linux VPS

Every release asset is architecture-qualified — there is no bare `installer`
or `aegis`: `installer-linux-amd64`, `installer-linux-arm64`,
`aegis-linux-amd64`, `aegis-linux-arm64`, `cdn-ip-pref-linux-amd64`,
`cdn-ip-pref-linux-arm64`, `cdn-ip-pref-windows-amd64.exe`. Always pick the
one matching `uname -m`; the wrong one fails with `Exec format error`.

`cdn-ip-pref` is the desktop tool (`tools/cdn_ip_pref`, Wails v3): it prefers
Cloudflare edge IPs and writes the result into `/etc/hosts`. The Windows
asset is a single-file executable (WebView2 is the only system dependency).

Install with:

**Interactive (simplest):** SSH into your server and run:

```bash
ARCH=$(uname -m); \
  case "$ARCH" in x86_64) ARCH=amd64 ;; aarch64|arm64) ARCH=arm64 ;; esac; \
  wget -O /root/installer "https://github.com/youugiuhiuh/Wuthering_Waves_Private_Server/releases/latest/download/installer-linux-$ARCH" && chmod +x /root/installer && ./installer
```

Follow the prompts to enter your Telegram Bot Token and Admin ID. Optionally configure Matrix or SimpleX for sensitive notification routing — the installer lets you pick Telegram, Matrix, SimpleX, Telegram + Matrix, or Telegram + SimpleX.

To update an existing installation, just run the same command again — the installer handles upgrades automatically.

**Headless (automation via SSH pipe):** download once, then pipe config via heredoc.

JSON format (best for simple ASCII values):
```bash
# The architecture is localized, and then the URL of the corresponding asset is handed over to the remoteARCH=$(uname -m); case "$ARCH" in x86_64) ARCH=amd64 ;; aarch64|arm64) ARCH=arm64 ;; esac
ssh root@YOUR_SERVER_IP "wget -qO /root/installer 'https://github.com/youugiuhiuh/Wuthering_Waves_Private_Server/releases/latest/download/installer-linux-$ARCH' && chmod +x /root/installer"
ssh -T root@YOUR_SERVER_IP /root/installer --setup-stdin <<'JSONEOF'
{"token":"YOUR_BOT_TOKEN","admin_id":"YOUR_ADMIN_ID","totp_secret":"","matrix_homeserver":"https://matrix.org","matrix_username":"@bot:matrix.org","matrix_password":"YOUR_PASSWORD","matrix_room_id":"!room:matrix.org"}
JSONEOF
```

Key=value format (avoids JSON quoting, recommended for passwords with special/non-ASCII characters):
```bash
# The architecture is localized, and then the URL of the corresponding asset is handed over to the remoteARCH=$(uname -m); case "$ARCH" in x86_64) ARCH=amd64 ;; aarch64|arm64) ARCH=arm64 ;; esac
ssh root@YOUR_SERVER_IP "wget -qO /root/installer 'https://github.com/youugiuhiuh/Wuthering_Waves_Private_Server/releases/latest/download/installer-linux-$ARCH' && chmod +x /root/installer"
ssh -T root@YOUR_SERVER_IP /root/installer --setup-keyval <<'KVEOF'
token=YOUR_BOT_TOKEN
admin_id=YOUR_ADMIN_ID
totp_secret=
matrix_homeserver=https://matrix.org
matrix_username=@bot:matrix.org
matrix_password=YOUR_PASSWORD
matrix_room_id=!room:matrix.org
KVEOF
```

> Fields `matrix_*` are optional. Set `totp_secret` to empty string to auto-generate. Using a heredoc (`<<'EOF'`) avoids shell injection — your password can contain any characters safely. The key=value format passes raw bytes without JSON escaping, making it the easier choice when passwords contain special or non-ASCII characters.

## Repository Contents

Releases include:

- `installer`: bootstrap program
- `aegis`: management-side executable

Use the installer first. It will prepare the runtime environment and deploy the required components automatically.

## Operations

After installation, the management interface can be used for:

- service status checks
- user and configuration maintenance
- deployment updates
- runtime diagnostics
- security and recovery operations

## Build

### Rust bot

```bash
cd rust/aegis
cargo build --release
```

### Go installer

```bash
cd go/installer
go build -o installer .
```

### SNI tester

```bash
cd sni_tester
go build .
```

## Release Flow

The CI/CD workflows build release artifacts from this repository and create releases with `aegis` and `installer` binaries.

Supported CI/CD platforms:

- GitHub Actions (`.github/workflows/public-release.yml`)
- GitLab CI (`.gitlab-ci.yml`)
- Azure Pipelines (`azure-pipelines.yml`)
- Bitbucket Pipelines (`bitbucket-pipelines.yml`)
- SourceHut Builds (`.build.yml`)

Trigger by bumping version in `rust/aegis/Cargo.toml` and pushing to default branch, or run manually with version input.

## Scope

The project focuses on:

- host bootstrap and secure initialization
- bot-driven operations and maintenance workflows over Telegram, Matrix, or SimpleX
- inbound configuration generation and lifecycle management
- routing, geo data, certificate, and kernel/network maintenance helpers

Supported management platforms:

| Platform | Flag | Notes |
| --- | --- | --- |
| Telegram | _(default)_ | |
| Matrix | `--matrix` | |
| SimpleX | `--simplex` | standalone; requires a local `simplex-chat` v7.0.0 — see [`docs/2026-09-16-simplex-platform.md`](docs/2026-09-16-simplex-platform.md) |
| Telegram + Matrix | `--all` | sensitive messages are routed to the Matrix room |
| Telegram + SimpleX | `--tg-simplex` | Telegram is the control surface; sensitive messages are routed to the SimpleX admin contact |

> On Matrix, messages with buttons render those buttons as an MSC3381 poll (clickable in Element and similar clients); a selection goes through the same callback path as Telegram. Note: with the `--all` launch shape (Telegram + Matrix), Matrix ingress is disabled, so this interaction does not apply. The old poll in the room after the process restarts fails (the map table is in memory) and needs to be resold /menu. The old option ends with poll.end (shown as "Ended") and does not occupy the point area.

## Disclaimer

This project is intended for educational and technical research purposes only.
Do not use it for commercial activities.

Wuthering Waves is a trademark of its respective owner. Please support the official game.
