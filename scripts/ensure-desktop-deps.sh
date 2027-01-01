#!/usr/bin/env bash
# 安装 cdn_ip_pref（Wails v3 桌面工具）所需的 GTK4 / WebKitGTK 开发库。
#
# 为什么单独一个脚本，而不是塞进 ensure-build-deps.sh：
#   只有桌面工具这条线需要它（build-cdn-ip-pref job）。aegis/installer 的
#   build 腿不该因为一段与它们无关的 apt 安装而变慢或挂住 —— 实测
#   run 53106505515：build(amd64) 的 Install System Build Dependencies 卡在
#   apt 上 10 分钟以上（同一时刻 build-cdn 的同类步骤只花 26s，build(arm64) 22s）。
#
# 挂住的机制：GitHub 的 ubuntu 镜像开机时 unattended-upgrades 会持有 dpkg 锁，
# 不带超时的 apt 会无限等锁，而 -qq 把 "Waiting for cache lock: ..." 也吞掉，
# 于是日志看起来完全静止。因此这里：
#   1. 所有 apt 调用带 -o DPkg::Lock::Timeout=120（等锁最多 120 秒就报错）
#   2. 整个安装套 timeout 420（等网络/等锁都不该把 job 挂死）
#   3. 失败是真失败（exit 1）：产物缺席时调用方要能立刻看出来
set -uo pipefail

PKGS=(libgtk-4-dev libwebkitgtk-6.0-dev libsoup-3.0-dev)
PC=(gtk4 webkitgtk-6.0 libsoup-3.0)
APT_OPTS=(-qq -o DPkg::Lock::Timeout=120)

deps_ok() {
  local p
  for p in "${PC[@]}"; do
    pkg-config --exists "$p" 2>/dev/null || return 1
  done
  return 0
}

if deps_ok; then
  echo "GTK4/WebKitGTK 开发库已就绪（gtk4 / webkitgtk-6.0 / libsoup-3.0），跳过安装"
  exit 0
fi

if ! command -v apt-get >/dev/null 2>&1; then
  echo "::error::无 apt-get，无法安装 GTK4/WebKitGTK 开发库（cdn-ip-pref 无法构建）" >&2
  exit 1
fi

SUDO=""
if [ "$(id -u)" != "0" ]; then
  command -v sudo >/dev/null 2>&1 || {
    echo "::error::非 root 且无 sudo，无法安装 GTK4/WebKitGTK 开发库" >&2
    exit 1
  }
  SUDO="sudo"
fi

export DEBIAN_FRONTEND=noninteractive

echo "安装 GTK4/WebKitGTK 开发库：${PKGS[*]}"
timeout 420 $SUDO apt-get "${APT_OPTS[@]}" update || echo "::warning::apt-get update 失败或超时，仍尝试安装"
if ! timeout 420 $SUDO apt-get "${APT_OPTS[@]}" install -y --no-install-recommends "${PKGS[@]}"; then
  echo "::error::GTK4/WebKitGTK 开发库安装失败或超时" >&2
  exit 1
fi

if deps_ok; then
  echo "  ✅ GTK4/WebKitGTK 开发库安装成功"
  pkg-config --modversion gtk4 webkitgtk-6.0 libsoup-3.0
  exit 0
fi
echo "::error::安装完成但 pkg-config 仍找不到 gtk4/webkitgtk-6.0/libsoup-3.0" >&2
exit 1
