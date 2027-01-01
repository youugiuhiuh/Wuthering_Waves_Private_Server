#!/usr/bin/env bash
# 构建 cdn_ip_pref 桌面工具（tools/cdn_ip_pref，Wails v3）的发布产物：
#   dist/cdn-ip-pref-linux-<arch>        —— 原生构建（CGO + GTK4 + WebKitGTK）
#   dist/cdn-ip-pref-windows-amd64.exe   —— 单文件 exe（CGO_ENABLED=0 纯 Go 交叉）
#
# 为什么单独一个脚本、单独一个 CI job，而不是塞进 build-release-artifacts.sh：
#   - Linux 腿必须原生构建（跨架构没有 GTK/WebKit 的 sysroot），与 aegis/installer
#     的「可交叉」模式相反；
#   - 它还要 node/npm + wails3，而 aegis/installer 不需要。混在同一个 job 里，
#     任一方缺工具链都会把对方一起带崩。
#     （实测 run 53104894602：go test 排在 wails3 build 之前，干净检出没有
#       frontend/dist，main.go 的 //go:embed all:frontend/dist 报
#       "no matching files found"，连带 aegis/installer 两条腿全挂。）
#
# 用法：scripts/build-cdn-ip-pref.sh <amd64|arm64>
#   host 与 <arch> 一致时才产 Linux 产物；amd64 host 另外产 Windows 单文件 exe。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="$ROOT/dist"
CDN_DIR="$ROOT/tools/cdn_ip_pref"
SLUG="cdn-ip-pref"

ARCH="${1:-$(uname -m)}"
case "$ARCH" in
x86_64) ARCH=amd64 ;;
aarch64 | arm64) ARCH=arm64 ;;
esac

host_arch() {
  case "$(uname -m)" in
  x86_64) echo amd64 ;;
  aarch64 | arm64) echo arm64 ;;
  *) uname -m ;;
  esac
}

# 工具链来自 mise.toml（node 与 go:wailsapp/wails/v3/cmd/wails3）。
# 缺了就真失败：不能让调用方以为产物已经产出。
for t in wails3 npm go; do
  command -v "$t" >/dev/null 2>&1 || {
    echo "::error::缺少 $t（应由 mise.toml 提供）" >&2
    exit 1
  }
done

mkdir -p "$DIST"

# ── Linux：只能原生 ────────────────────────────────────────────────────
if [ "$(host_arch)" = "$ARCH" ]; then
  echo "==> 构建 $SLUG-linux-$ARCH（原生，GTK4 + WebKitGTK）"
  # 顺序不能反：wails3 build 先 npm install + vite build 生成 frontend/dist，
  # 再 go build。go test 必须排在它后面 —— 干净检出没有 frontend/dist 时
  # //go:embed all:frontend/dist 直接编译失败。
  (cd "$CDN_DIR" && wails3 build && go test ./...)
  cp "$CDN_DIR/bin/cdn-ip-pref" "$DIST/$SLUG-linux-$ARCH"
  chmod +x "$DIST/$SLUG-linux-$ARCH"
else
  echo "::warning::跳过 $SLUG-linux-$ARCH（需要原生 GTK4/WebKitGTK，无法交叉构建）"
fi

# ── Windows：单文件 exe，纯 Go 交叉 ────────────────────────────────────
# 不需要 mingw（CGO_ENABLED=0 是 windows 任务的默认），也不需要 NSIS
# （那是安装器链路，这里只出裸 exe）。
# 只在 amd64 host 上做：windows 任务默认 GOARCH 跟随 host 架构，
# 在 arm64 host 上会产出没人要的 windows-arm64 变体。
if [ "$(host_arch)" = "amd64" ]; then
  echo "==> 构建 $SLUG-windows-amd64.exe（CGO_ENABLED=0 交叉）"
  (cd "$CDN_DIR" && wails3 build GOOS=windows)
  cp "$CDN_DIR/bin/cdn-ip-pref.exe" "$DIST/$SLUG-windows-amd64.exe"
else
  echo "::warning::跳过 $SLUG-windows-amd64.exe（只在 amd64 host 上交叉构建）"
fi

ls -lh "$DIST"
