# SPEC: 初次安裝時由 installer 立即安裝安全更新並在需要時重開機（純 Go）

- 狀態：待批准（本文件只描述設計，不改代碼）
- 日期：2026-12-23

## 1. 問題與意圖

初次安裝的 VPS 通常沒有任何安全更新。現況 installer（`go/installer/main.go`）只做
`apt-get install -y qrencode libcap2-bin`（`installDependencies`, main.go:182），不更新系統；
Rust 側的維護/系統升級只有在管理員於 bot 手動觸發時才執行。結果是服務以 root 上線，
主機在下次手動維護前一直未打補丁。

目標：初次安裝時由 Go installer 只安裝 **安全更新**（security suite 來源的套件），
若更新後需要重開機才生效，安裝收尾後自動重開機；不改 Rust、不配置 `unattended-upgrades`。

## 2. 範圍

- 僅 **初次安裝**（`config.enc` 不存在）執行一次；重裝/更新路徑不執行。
- 僅改 Go（`go/installer/main.go`、測試、i18n）。
- 不做：不改 Rust、不安裝/不寫 `unattended-upgrades`/timer、不升級非安全來源的套件、
  不自動重開機以外的重啟管理。

## 3. 設計

### 3.1 只升級安全更新（Debian/Ubuntu，純 apt）

新增於 `go/installer/main.go`：

1. 無 `apt-get`：印警告跳過（沿用 `installDependencies` 非 apt 行為）。
2. `apt-get update`。
3. `LC_ALL=C apt list --upgradable` → 解析每行 `pkg/suite[,suite...] ver arch [upgradable from: ...]`，
   保留 suite 列表中含 `security` 的套件名（如 `jammy-security`、`bookworm-security`、
   `noble-updates,noble-security`）。純函式 `securityUpgradePackages(output string) []string` 便於單測。
4. 清單為空：印「無可用安全更新」正常結束。
5. 非空：`apt-get install -y <pkg1> <pkg2> ...`（讓 apt 一併補上新依賴；不升級未列出的套件）。
6. 任一步失敗回傳錯誤。

呼叫點：`downloadAndDeployAegis()` 開頭（三個入口 installAegis / installFromStdin /
installFromKeyVal 都經此），先以 `os.Stat(configPath)` 判定不存在（初次安裝）才執行，
且排在 `installDependencies()` 之前（順帶刷新 apt 索引）。

**fail-closed**：更新失敗即印紅字並中止整個安裝（`downloadAndDeployAegis` 回 `""`），
不部署 aegis、不寫 unit、不啟動服務。

### 3.2 需要時重開機

- 判定：`/var/run/reboot-required` 存在（Debian/Ubuntu 標準；`/run/reboot-required` 同一路徑）。
- 時機：整個安裝完成、服務已 enable 且 restart 成功並印完提示之後，兩條收尾路徑都呼叫
  同一 helper `rebootIfRequired()`：`installAegis()` 結尾與 `finishDeploy()` 結尾。
- 行為：印黃字提示（重開機原因），延遲 10 秒讓使用者看清/保存上方 TOTP 密鑰，再
  `systemctl reboot`；reboot 指令失敗只印警告，不改安裝成功狀態。不需要重開機則無動作。
- 純判定函式 `rebootRequired(flagExists bool) bool`（或直接讀檔）便於單測。

### 3.3 測試與 i18n

- `go/installer/main_test.go`：
  - `securityUpgradePackages` 解析：只留 security suite、含 `-updates,security` 複合、忽略 `-updates`、空輸出。
  - 指令組裝函式回傳 `apt-get update` / `apt-get install -y ...` 正確參數。
  - 錯誤傳播（apt 失敗 → 回錯誤）以可注入 runner 或最小純函式驗證。
- `go/installer/i18n/{zh,en,ja}.json`：補升級與重開機相關新 key。

## 4. 涉及檔案

- `go/installer/main.go`
- `go/installer/main_test.go`
- `go/installer/i18n/zh.json`、`en.json`、`ja.json`

## 5. 驗證

- `go test ./...`（`go/installer`）全綠。
- 驗收：無 `config.enc` 的乾淨 Debian/Ubuntu 環境跑 installer，確認只升級 security 來源套件；
  若產生 `/var/run/reboot-required`，安裝完成後會提示並重開機；重裝（已有配置）不執行。
