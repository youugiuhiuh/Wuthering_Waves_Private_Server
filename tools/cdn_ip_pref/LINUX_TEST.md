# Linux 定时任务与开机自启动测试清单（待实机验证）

对应代码：`tools/cdn_ip_pref`（scheduler_linux.go / headless.go / runlock.go / elevate_linux.go / frontend）

> 状态说明：Windows 已实机验证；Linux 分支已通过交叉编译（`GOOS=linux CGO_ENABLED=0 go build -tags 'production purego'`）、`go test ./...`，以及 **2027-01-01 在 Ubuntu 26.10 / GNOME Wayland / systemd 261 上的实机验证**（详见下文各条实测备注）。GUI 点击类流程（注销重登、pkexec 取消授权、托盘交互）与「重启不登录桌面」项仍需人工复核。本清单覆盖 Linux 的开机自启动（XDG autostart）与后台定时优选（systemd timer）。

## 1. 环境与构建

- [ ] Linux 桌面环境（X11 或 Wayland，GNOME/KDE 等支持 XDG autostart 与托盘的环境），且 systemd 为 PID 1：
  ```bash
  systemctl --version
  systemctl is-system-running
  echo "$XDG_CURRENT_DESKTOP $XDG_SESSION_TYPE"
  ```
- [ ] 依赖：Go 1.27+、Node.js/npm、Wails CLI v3.2+、GTK4/WebKitGTK 运行/开发库、polkit（`pkexec`）、systemd：
  ```bash
  go version
  node --version
  npm --version
  wails3 version
  command -v pkexec systemctl systemd-analyze
  ```
- [ ] 原生 Linux 构建：
  ```bash
  cd <repo>/tools/cdn_ip_pref
  go test ./...
  wails3 build
  ls -l bin/cdn-ip-pref
  ```
- [ ] 构建产物可直接启动 GUI，托盘图标与窗口正常（先不启用自启动）。
- [ ] 记录测试环境：发行版/内核、桌面环境、session 类型（X11/Wayland）、用户是否在 `sudo`/admin 组、`id` 输出。

## 2. 开机自启动（托盘 GUI，非提权）

入口：设置 →「启动与定时」→「开机自启动（托盘）」开关。

- [ ] 打开开关后，检查生成：
  ```bash
  cat "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/cdn-ip-pref.desktop"
  ```
  预期内容包含：
  ```ini
  [Desktop Entry]
  Type=Application
  Name=CDN IP Pref
  Exec="<exe 绝对路径>" --background
  X-GNOME-Autostart-enabled=true
  Hidden=false
  NoDisplay=false
  Terminal=false
  ```
  路径含空格/中文时 `Exec=` 正确加引号转义，不出现换行/额外 Desktop Entry 键注入。
- [ ] 设置页状态「开机自启动（托盘）」变为已开启，`autostartDetail` 显示 `.desktop` 路径。
- [ ] 退出应用后注销并重新登录桌面：应用自动启动；窗口默认隐藏，仅托盘图标存在；`--background` 进程存活且无主窗口。
- [ ] 单击托盘图标显示窗口；关闭窗口仍回到托盘，不退出进程。
- [ ] 关闭开关后 `.desktop` 文件被删除；注销重登不再自动启动；再次打开可重复创建（幂等）。
- [ ] 自定义 `XDG_CONFIG_HOME` 时文件写到 `$XDG_CONFIG_HOME/autostart/cdn-ip-pref.desktop`。
- [ ] 通过桌面「启动应用程序」设置界面查看/禁用该条目行为正常。
- [ ] 修改 exe 路径（移动/重命名程序）后开启/关闭开关会按当前 exe 重写或删除正确路径。

## 3. 后台定时优选（systemd system timer，root）

入口：设置 →「自动更新」填写 `0.5` 或 `1`（小时）→「保存配置」。

### 3.1 安装与更新流程

- [ ] 首次保存 `auto_interval_hours > 0` 时弹出 pkexec 授权框；授权前不产生任何单元或副本文件。
- [ ] 点取消 pkexec：
  - GUI 显示授权失败错误；
  - `/etc/systemd/system/cdn-ip-pref-apply.*` 与 `/usr/local/libexec/cdn-ip-pref/` 不新增/不修改；
  - 已有旧任务（如有）保持不变；
  - 配置本身已保存（`~/.config/cdn-ip-pref/config.json` 中 `auto_interval_hours` 为新值）。
- [ ] 授权成功后检查受保护目录：
  ```bash
  ls -la /usr/local/libexec/cdn-ip-pref/
  stat -c '%U:%G %a %n' /usr/local/libexec/cdn-ip-pref /usr/local/libexec/cdn-ip-pref/cdn-ip-pref /usr/local/libexec/cdn-ip-pref/schedule.json
  sha256sum /usr/local/libexec/cdn-ip-pref/cdn-ip-pref bin/cdn-ip-pref
  cat /usr/local/libexec/cdn-ip-pref/schedule.json
  ```
  预期：目录 root:root；副本 `root:root 755`；哈希与当前构建 exe 一致；`schedule.json` 含 `"version": 2`、`"interval_hours": 0.5/1`、`config_path` 为用户配置文件绝对路径。
- [ ] 检查 systemd 单元：
  ```bash
  cat /etc/systemd/system/cdn-ip-pref-apply.service
  cat /etc/systemd/system/cdn-ip-pref-apply.timer
  stat -c '%U:%G %a %n' /etc/systemd/system/cdn-ip-pref-apply.service /etc/systemd/system/cdn-ip-pref-apply.timer
  systemd-analyze verify /etc/systemd/system/cdn-ip-pref-apply.service /etc/systemd/system/cdn-ip-pref-apply.timer
  ```
  预期：
  - service：`Type=oneshot`，`ExecStart=/usr/local/libexec/cdn-ip-pref/cdn-ip-pref --scheduled-apply --config "<用户配置路径>"`，含 `NoNewPrivileges=yes`、`PrivateTmp=yes`、`ProtectSystem=strict`、`ProtectHome=read-only`、`ReadWritePaths=/etc <配置目录>`；
  - timer：`OnBootSec=2min`、`OnUnitActiveSec=<N>min`（0.5h → 30min，1h → 60min）、`AccuracySec=1min`、`Persistent=true`、`Unit=cdn-ip-pref-apply.service`；
    - 实测备注：`Persistent=true` 会让 timer 在 `enable`/`restart` 的瞬间补跑一次服务（首次安装即触发一次完整探测，约 1.5 分钟），不是等到 `OnBootSec`；
  - 单元文件 `root:root 644`，verify 无报错。
- [ ] 检查启用状态：
  ```bash
  systemctl is-enabled cdn-ip-pref-apply.timer
  systemctl status cdn-ip-pref-apply.timer --no-pager
  systemctl list-timers --all | grep cdn-ip-pref
  ```
  预期 timer enabled/active，下次时间显示。
- [ ] GUI 设置页状态显示「后台定时任务 已安装（…，每 N 小时）」、「受保护副本 已同步」、「下次计划运行」时间。
- [ ] 修改间隔（如 0.5 → 1）并保存：再次弹 pkexec；授权后 timer 的 `OnUnitActiveSec` 更新且 timer 被 restart；不产生重复 unit/任务。
- [ ] 关闭定时（设为 0 并保存）：弹 pkexec 授权；授权后 `systemctl disable --now cdn-ip-pref-apply.timer`，unit 文件、受保护副本、`schedule.json` 清除，`systemctl list-unit-files | grep cdn-ip-pref` 为空；取消授权时旧 timer 保留。
- [ ] 重建 exe 后（受保护副本与当前 exe 哈希不一致）：状态显示「与当前 exe 不一致，建议同步」；点击「同步受保护副本」弹 pkexec；授权后副本哈希一致，若 timer 已安装则重启 timer；取消授权副本不变。

### 3.2 实际执行验证

- [ ] 等 `OnBootSec=2min` 首次触发，或立即手动验证：
  ```bash
  sudo systemctl start cdn-ip-pref-apply.service
  systemctl list-timers --all | grep cdn-ip-pref
  journalctl -u cdn-ip-pref-apply.service -n 50 --no-pager
  systemctl show cdn-ip-pref-apply.service -p Result -p ExecMainStatus -p ExecMainStartTimestamp
  ```
- [ ] 应用日志追加 `[YYYY-MM-DD HH:MM:SS] cdn-ip-pref applied: ...` 或 `FAILED: ...`：
  ```bash
  tail -n 30 ~/.config/cdn-ip-pref/cdn-ip-pref.log
  ```
- [ ] `/etc/hosts` 受管区块被更新（或 `keep` 保持）；原有内容、BOM/换行风格未破坏；无残留在 `/etc` 的临时文件：
  ```bash
  cat /etc/hosts
  ls -la /etc/.cdn-ip-pref-hosts.* 2>/dev/null || echo "no temp files"
  ```
- [ ] 权限与所有者：root 服务写出的日志/备份恢复为用户所有，普通 GUI 可继续追加日志/保存配置（备份可能在首次写入时生成）：
  ```bash
  stat -c '%U:%G %a %n' ~/.config/cdn-ip-pref/config.json ~/.config/cdn-ip-pref/cdn-ip-pref.log ~/.config/cdn-ip-pref/hosts.backup
  ```
  预期已存在的日志/备份所有者为当前登录用户（不是 root）。
- [ ] 连续触发两次受管写入不产生异常，hosts 受管区块幂等、无重复块。
- [ ] 配置路径含空格/中文（必要时临时用 `CDN_IP_PREF_CONFIG` 或修改用户目录测试）：systemd `ExecStart` 引号解析正确，服务可启动且日志路径正确。
  - 实测备注：待测配置目录必须放在 `$HOME` 下，不要放 `/tmp` —— unit 有 `PrivateTmp=yes`，服务进程看不到宿主 `/tmp`；`CDN_IP_PREF_CONFIG` 环境变量对 systemd unit 也不生效（只能通过 `--config` 传）。

### 3.3 无界面模式与锁

- [ ] 直接以普通用户手动测试无界面模式（预期在写 hosts 时失败，不弹图形界面）：
  ```bash
  bin/cdn-ip-pref --scheduled-apply --config "$HOME/.config/cdn-ip-pref/config.json"; echo "exit=$?"
  ```
  预期退出码 1，日志追加 `FAILED: ...`，不会创建/覆盖 hosts。
  - 实测备注：该退出码只在**确实需要改写 hosts** 时出现。若本次决策全为 `keep` 且渲染结果与现有 `/etc/hosts` 逐字节相同（`WriteHosts` 提前返回），非 root 也会 **exit 0** 并在日志写 `applied: ...`。要复现失败路径，可用一份含新域名的配置（新增条目必须写入 hosts）。
- [ ] 以 root 手动运行（验证无界面模式完整流程）：
  ```bash
  sudo /usr/local/libexec/cdn-ip-pref/cdn-ip-pref --scheduled-apply --config "$HOME/.config/cdn-ip-pref/config.json"; echo "exit=$?"
  ```
  预期退出码 0（失败时为 1），日志有 `applied` 报告，`/etc/hosts` 符合预期。
- [ ] 无效配置（`outbound_interface` 填不存在的网卡且 `require_direct=true`）通过 systemd 服务运行：退出码 1，日志 `FAILED: ...`（报 unknown network interface/cannot resolve 类错误），hosts 不变。
- [ ] TUN 直连绕过（Xray-core TUN 与 sing-box TUN 下各验证一次）：`outbound_interface` 留空、`require_direct=true`，触发定时任务：
  ```bash
  sudo systemctl start cdn-ip-pref-apply.service
  journalctl -u cdn-ip-pref-apply.service --no-pager -n 80
  tail -40 ~/.config/cdn-ip-pref/cdn-ip-pref.log
  ```
  - 预期：日志显示成功/applied，无 `DirectBindError`；自动选择物理网卡（如 `enp7s0`），不能选中 `xray_tun` / `singbox_tun`；`/etc/hosts` 按正常规则更新。
  - 预期：root 服务在 `ProtectSystem=strict` 下仍能读取 `/sys/class/net/<iface>/{type,flags,tun_flags,device}` 与 `/proc/net/route`，并通过 `SO_BINDTOIFINDEX`（旧内核回退 `SO_BINDTODEVICE`）绑定物理网卡。
  - 反向校验：`outbound_interface` 显式填 `xray_tun` / `singbox_tun` 或其 ifIndex，服务退出非 0、日志 `FAILED: 网卡 ... 是 TUN/虚拟网卡`，hosts 不变。
  - 注意：配置必须 `require_direct=true`；设 `false` 时服务会允许未绑定降级，TUN 下可能走 TUN。
- [ ] 锁文件互斥（OS 建议锁 `flock`，空/旧锁文件不再阻塞，锁文件永不删除）：
  - 用另一个进程持有锁再运行 `--scheduled-apply`：例如
    ```bash
    flock -n -x ~/.config/cdn-ip-pref/.cdn-ip-pref-run.lock -c 'sleep 5' &
    bin/cdn-ip-pref --scheduled-apply --config "$HOME/.config/cdn-ip-pref/config.json"; echo "exit=$?"  # 预期 2
    ```
  - 等待持锁进程退出或 kill 后再次运行：应自动可获取锁（内核释放），无需手工删除锁文件或等待 stale；
  - 定时任务运行期间在 GUI 点「立即优选并写入/仅测速」：应被同一把锁拒绝并显示 `another run is in progress`（不会同时写 hosts）。
- [ ] 运行结束后锁文件仍保留（作为 flock 载体，不删除），但已解锁：
  ```bash
  ls -la ~/.config/cdn-ip-pref/.cdn-ip-pref-run.lock   # 文件存在；fuser/flock 测试可重新获取锁
  ```

### 3.4 重启与安全加固

- [ ] 重启系统后不登录图形桌面，等待/检查 timer 是否会运行（root system timer 不依赖图形会话；`ReadWritePaths`/`ProtectHome=read-only` 允许读配置目录）：
  ```bash
  systemctl list-timers --all | grep cdn-ip-pref
  journalctl -b -u cdn-ip-pref-apply.service --no-pager
  ```
- [ ] 服务安全评分（记录结果，关注 sandbox 项）：
  ```bash
  systemd-analyze security cdn-ip-pref-apply.service --no-pager
  ```
- [ ] 受保护副本防篡改：普通用户尝试改写副本/单元应失败：
  ```bash
  echo x >> /usr/local/libexec/cdn-ip-pref/cdn-ip-pref        # 应 Permission denied
  echo x >> /etc/systemd/system/cdn-ip-pref-apply.service     # 应 Permission denied
  ```
- [ ] `namei -l /usr/local/libexec/cdn-ip-pref/cdn-ip-pref` 检查父目录均非普通用户可写。
- [ ] 非 systemd 环境（若存在）设置页显示当前平台不支持/不崩溃（`scheduler_other.go` 分支）。

## 4. 需要记录的信息

- [ ] Linux 发行版/内核、桌面环境、X11/Wayland、`id`、`systemctl --version`
- [ ] `cat ~/.config/autostart/cdn-ip-pref.desktop`
- [ ] `cat /etc/systemd/system/cdn-ip-pref-apply.service` 与 `.timer`
- [ ] `systemctl list-timers --all | grep cdn-ip-pref`、`systemctl status`、`journalctl -u cdn-ip-pref-apply.service`
- [ ] `~/.config/cdn-ip-pref/cdn-ip-pref.log` 成功与失败日志片段
- [ ] `stat` 输出的受保护副本/单元/日志/备份所有者与权限
- [ ] pkexec 取消、安装、修改间隔、同步副本、卸载各场景的 GUI 提示与退出状态
- [ ] 失败步骤的截屏/终端输出与清单勾选结果

## 5. 已知风险与待确认点

- 当前 Linux 分支只在 Windows 上做过交叉编译与 `go test ./...`，真实 systemd/pkexec/桌面自启动需按本清单实机验证。
- `ProtectSystem=strict` + `ReadWritePaths=/etc <配置目录>`：需要确保 `/etc` 写入（hosts 同目录临时文件）和用户配置目录路径在 systemd 中有效；如发行版 SELinux/AppArmor 拦截，需记录 `journalctl` 报错。
- systemd root 服务读取 `/sys/class/net` 做 TUN/虚拟网卡筛选、绑定物理网卡（`SO_BINDTOIFINDEX`/`SO_BINDTODEVICE`）需要实机确认；若 `ProtectSystem`/发行版安全策略拦截 sysfs 读取或绑定，记录 `journalctl` 错误。
- 定时任务以 root 运行受保护副本；不要在用户可写目录直接运行 systemd unit 中的 exe（已通过 `/usr/local/libexec/cdn-ip-pref/` 规避）。
- 0.5 小时 = 30 分钟（systemd `OnUnitActiveSec=30min`）；小于 1 分钟会被取整为 1 分钟。
- 非 systemd 发行版（如 Alpine/容器无 systemd）不支持后台定时任务。
