# CDN IP Pref (Go + Wails v3) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans. Steps use checkbox (`- [ ]`).

**Goal:** Go + Wails v3 单二进制应用（GUI + 托盘）实现 Cloudflare 边缘 IP 优选与安全 hosts 写入。

**Architecture:** Wails v3 vanilla 模板（Go backend + Vite/TS frontend），Go 核心分包 `internal/{config,netdirect,select,hosts,service}` 纯标准库+x/sys 可独立 `go test`；`appservice.go` 暴露 Wails bindings；`main.go` 创建窗口/托盘/定时调度；删除原 Python/uv 版。

**Tech Stack:** Go 1.27.5、Wails v3.2.0、GTK4/WebKitGTK6(Linux)、Node/npm+Vite/TS(frontend build)、Go testing。

**Spec:** `docs/superpowers/specs/2026-12-31-cdn-ip-pref-wails-v3-design.md`

## Global Constraints

- 目标目录 `tools/cdn_ip_pref/`；删除原 Python/uv 项目文件。
- 核心 Go 包不依赖 Wails（`go test ./internal/...` 可独立跑）。
- 内置 CF 官方 15 个 IPv4 段；不读代理/DNS；直连 fail-closed：Linux `SO_BINDTODEVICE=25`，Windows `IP_UNICAST_IF=31` + 网络字节序索引，通过 `net.Dialer.Control` 在 connect 前设置。
- 语义沿用 Python 版已验证决策：cfg 校验、抽样(/12 下限、/31/32)、延迟/丢包过滤、机房分层、吞吐初赛/决赛、逐域名 HEAD + 403/503 小 GET 限 200/403/503 识别 `\b1034\b|\b1003\b`、全部候选受限才 return_dns、连续 2 次 429 跳过保留、基线 429 保留、≥15% 且 ≥30ms 才切换并复核、download_test=false 全局延迟排序。
- hosts：受管区块标记 `# >>> cdn-ip-pref begin` / `# <<< cdn-ip-pref end <<<`；UTF-8/ASCII(含 BOM) 支持、UTF-16 拒绝；区块外受管域名任何映射（单/多别名/IPv6）、其他工具区块冲突、标记不平衡/不在末尾都中止；备份 `hosts.backup`、同目录临时文件+rename+读回校验、失败恢复原内容、rollback 校验备份编码；写后 flush DNS。
- Wails GUI：单页配置编辑/保存校验、dry-run、apply、rollback、结果表、日志、状态/接口；关闭窗口隐藏到托盘（可退出）；托盘菜单打开窗口/立即优选/仅测速/回滚/退出；`auto_interval_hours` 热重载（轮询配置）。
- 权限不足（写 hosts / Linux 绑定）明确返回错误，不降级（`require_direct=false` 才允许显式无绑定降级）。
- 所有修改必须构建通过：`go test ./...`、`wails3 build`（Linux 本机）；不要跳过测试或加 lint 抑制。

## Tasks

### Task 1: 项目脚手架 + config
- Files: `tools/cdn_ip_pref/{go.mod,main.go,appservice.go}` + Wails scaffold、`internal/config/{config.go,config_test.go}`
- Test: 默认 15 段 IPv4；空/非法域名；域去重小写；bad bool/int/float/type/range(/0,/8,/31,/32)；init/save roundtrip；atomic save。
- 验证：`go test ./internal/config -v`，`wails3 build` 初跑。

### Task 2: select 纯逻辑
- Files: `internal/select/{select.go,select_test.go}`
- Test: 固定 seed 抽样只含指定段、/31、/32、/12 限制、上限；过滤 boundary；colo 轮转；download 200/206 + 95%；median 空/偶数；1034/1003 词边界；HEAD 白名单；should_switch 边界。

### Task 3: netdirect
- Files: `internal/netdirect/{net.go,net_test.go}`
- Test: `/proc/net/route` 跳过 tun/取最低 metric/同 metric 歧义返回空；Windows route 过滤虚拟+metric；`applyOutbound` fake socket 校验 Linux setsockopt(25, `eth0\0`) 与 Windows setsockopt(31, network order)；DirectBindError propagation；fake TLS 响应解析、proxy env 不影响、trace colo、download 状态/字节。
- 实现 `Dialer.Control` 绑定、原始 `crypto/tls` HTTP/1.1、trace/download。

### Task 4: hosts
- Files: `internal/hosts/{hosts.go,hosts_test.go}`
- Test: decode UTF8/BOM/UTF16拒绝；建块/幂等/CRLF/删块；坏标记/非末尾；外部单别名/多别名/IPv6/其他工具块冲突；write 备份/读回/失败不改原文件/空文件恢复；rollback 无备份/坏备份报错；flush 容错。

### Task 5: service 流水线
- Files: `internal/service/{service.go,service_test.go}`
- Test fake Prober：正常写 hosts；1034全部受限 return_dns 删除；部分受限+失败 keep；单/双429；基线不切换/切换复核/基线429保留；dry-run 不改；绑定错误 fail-closed；require_direct=false fallback；写失败不改 hosts；下载全失败淘汰；download_test=false 延迟排序。
- 并发用 goroutines + semaphore；输出 Decision/RunResult/JSON 可序列化 + report 文本。

### Task 6: Wails bindings + GUI + 托盘
- Files: `appservice.go`（绑定方法：GetState/GetConfig/SaveConfig/DryRun/Apply/Rollback/GetLog/IsRunning；事件推送 status/log；`runLocked` 防重入；权限错误友好提示）、`main.go`（Wails 选项、窗口、`SystemTray` 菜单、关闭隐藏、定时 goroutine 读配置变更）、`frontend/{index.html,style.css,main.ts}`、`build/config.yml`、`Taskfile.yml`。
- 验证：`wails3 build` 成功生成 `bin/cdn-ip-pref`；`go test ./...` 全过；可 headless/编译检查；真实窗口/托盘在本机 XDG wayland 无法自动化，至少 build+启动 smoke（带超时若环境允许）。

### Task 7: README + 全量验证
- Files: `tools/cdn_ip_pref/README.md`，`.gitignore` 含 `bin/`、`frontend/node_modules/`、`frontend/dist/`、`frontend/bindings/`。
- 验证：`go test ./...`、`wails3 build`、`wails3 run` smoke/超时退出（可选）、`git status` 检查依赖/lock 跟踪；清理旧 Python/uv 文件与旧计划不适用。
