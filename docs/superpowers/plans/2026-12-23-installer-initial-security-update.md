# Installer Initial Security Update Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 初次安裝時由 Go installer 只套用 security 來源的套件更新，並在需要重開機時於安裝收尾自動重開機。

**Architecture:** 全部改動集中在 `go/installer/main.go`。純函式負責解析 `apt list --upgradable` 與組裝 apt 參數；可注入的 orchestrator 串起 `apt-get update` → 篩安全套件 → `apt-get install -y`；`downloadAndDeployAegis()` 在 `config.enc` 不存在時先跑它（fail-closed）。reboot 判定與延遲重開機放在兩條安裝收尾路徑。

**Tech Stack:** Go 1.27、`go test`、apt（Debian/Ubuntu）、i18n JSON（zh/en/ja）。

**Spec:** `docs/specs/SPEC-installer-initial-system-upgrade.md`

## Global Constraints

- 只改 Go：`go/installer/main.go`、`go/installer/main_test.go`、`go/installer/i18n/{zh,en,ja}.json`；不改 `rust/`。
- 不安裝/不寫入/不配置 `unattended-upgrades`、timer、needrestart。
- 只升 suite 名含 `security` 的套件；不升其他套件。
- 只初次安裝（`/etc/wwps/aegis/config.enc` 不存在）執行；重裝/更新路徑跳過。
- apt 失敗 fail-closed：中止安裝、不部署 aegis、不啟動服務。
- reboot 判定 = `/var/run/reboot-required` 存在；提示後等 10 秒再 `systemctl reboot`；reboot 失敗只警告。
- 三語 locale key 必須齊全（`go/installer/i18n/i18n_test.go` 有 key parity 檢查）。
- i18n key 前綴沿用既有風格：`security.*`、`reboot.*`。

## Review Focus

- `apt list --upgradable` 每行格式 `pkg/suite[,suite...] ver arch [upgradable from: ...]`：複合 suite（`jammy-updates,jammy-security`）要收、純 `-updates` 不要收、`Listing...`/空行/警告行要忽略。
- 無 `apt-get` 不打斷安裝（與 `installDependencies` 非 apt 行為一致）；有 `apt-get` 時任何一步失敗都必須向上回傳，`downloadAndDeployAegis` 回 `""`。
- 重裝/更新時 `config.enc` 已存在：不得呼叫 apt 升級。
- `/var/run/reboot-required` 不存在時不得 sleep 或呼叫 `systemctl reboot`。

---

### Task 1: 解析安全套件清單與組裝安裝參數

**Files:**
- Modify: `go/installer/main.go`
- Test: `go/installer/main_test.go`

**Interfaces:**
- Consumes: 無
- Produces:
  - `func securityUpgradePackages(output string) []string` — 從 `LC_ALL=C apt list --upgradable` 輸出取出 suite 含 `security` 的套件名（保序、去重）。
  - `func securityUpgradeInstallArgs(pkgs []string) []string` — 回傳 `[]string{"install", "-y", pkgs...}`。

- [ ] **Step 1: Write the failing tests** in `go/installer/main_test.go`

```go
func TestSecurityUpgradePackages(t *testing.T) {
	output := `Listing...
curl/jammy-updates,jammy-security 7.81.0-1ubuntu1.20 amd64 [upgradable from: 7.81.0-1ubuntu1.15]
openssl/jammy-security 3.0.2-0ubuntu1.19 amd64 [upgradable from: 3.0.2-0ubuntu1.15]
vim/jammy-updates 2:8.2.3995-1ubuntu2.20 amd64 [upgradable from: 2:8.2.3995-1ubuntu2.8]
openssl/jammy-security 3.0.2-0ubuntu1.19 amd64 [upgradable from: 3.0.2-0ubuntu1.15]
`
	got := securityUpgradePackages(output)
	want := []string{"curl", "openssl"}
	if !slices.Equal(got, want) {
		t.Fatalf("securityUpgradePackages() = %v, want %v", got, want)
	}
	if got := securityUpgradePackages("Listing...\n"); len(got) != 0 {
		t.Fatalf("empty output => %v, want none", got)
	}
	if got := securityUpgradePackages(""); len(got) != 0 {
		t.Fatalf("blank output => %v, want none", got)
	}
}

func TestSecurityUpgradeInstallArgs(t *testing.T) {
	got := securityUpgradeInstallArgs([]string{"curl", "openssl"})
	want := []string{"install", "-y", "curl", "openssl"}
	if !slices.Equal(got, want) {
		t.Fatalf("securityUpgradeInstallArgs() = %v, want %v", got, want)
	}
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd go/installer && go test -run 'TestSecurityUpgrade' ./...`
Expected: compile error `undefined: securityUpgradePackages` / `undefined: securityUpgradeInstallArgs`.

- [ ] **Step 3: Implement in `go/installer/main.go`** (near the command helpers)

```go
// securityUpgradePackages 只保留來自 security suite 的可升級套件。
// 每行格式: pkg/suite[,suite...] version arch [upgradable from: ...]
func securityUpgradePackages(output string) []string {
	seen := make(map[string]bool)
	var pkgs []string
	for _, line := range strings.Split(output, "\n") {
		fields := strings.Fields(line)
		if len(fields) == 0 {
			continue
		}
		name, suites, ok := strings.Cut(fields[0], "/")
		if !ok || name == "" {
			continue
		}
		if strings.Contains(suites, "security") && !seen[name] {
			seen[name] = true
			pkgs = append(pkgs, name)
		}
	}
	return pkgs
}

func securityUpgradeInstallArgs(pkgs []string) []string {
	return append([]string{"install", "-y"}, pkgs...)
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd go/installer && go test -run 'TestSecurityUpgrade' ./...`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add go/installer/main.go go/installer/main_test.go
git commit -m "feat(installer): parse security-only upgradable packages"
```

---

### Task 2: 執行安全更新並接入初次安裝流程

**Files:**
- Modify: `go/installer/main.go`
- Modify: `go/installer/i18n/zh.json`, `go/installer/i18n/en.json`, `go/installer/i18n/ja.json`
- Test: `go/installer/main_test.go`

**Interfaces:**
- Consumes: Task 1 的 `securityUpgradePackages(string) []string`、`securityUpgradeInstallArgs([]string) []string`。
- Produces:
  - `func upgradeSecurityPackagesWith(lookPath func(string) (string, error), run func(name string, args ...string) error, listOutput func() ([]byte, error)) error`
  - `func upgradeSecurityPackages() error`
  - `func shouldRunInitialSecurityUpgrade(configPath string) bool`
  - `func runCmdStreaming(name string, args ...string) error`
  - `func aptListUpgradable() ([]byte, error)`

- [ ] **Step 1: Write the failing tests** in `go/installer/main_test.go`

```go
func TestUpgradeSecurityPackagesWith(t *testing.T) {
	var calls [][]string
	run := func(name string, args ...string) error {
		calls = append(calls, append([]string{name}, args...))
		return nil
	}
	list := func() ([]byte, error) {
		return []byte("Listing...\ncurl/jammy-updates,jammy-security 7.81 amd64 [upgradable from: 7.80]\nvim/jammy-updates 1.0 amd64 [upgradable from: 0.9]\n"), nil
	}
	if err := upgradeSecurityPackagesWith(exec.LookPath, run, list); err != nil {
		t.Fatalf("unexpected error: %v", err)
	}
	want := [][]string{
		{"apt-get", "update"},
		{"apt-get", "install", "-y", "curl"},
	}
	if len(calls) != len(want) {
		t.Fatalf("calls = %v, want %v", calls, want)
	}
	for i := range want {
		if !slices.Equal(calls[i], want[i]) {
			t.Fatalf("calls[%d] = %v, want %v", i, calls[i], want[i])
		}
	}
}

func TestUpgradeSecurityPackagesWithNoAptSkips(t *testing.T) {
	noApt := func(string) (string, error) { return "", errors.New("not found") }
	run := func(string, ...string) error { t.Fatal("apt must not run without apt-get"); return nil }
	list := func() ([]byte, error) { t.Fatal("apt list must not run without apt-get"); return nil, nil }
	if err := upgradeSecurityPackagesWith(noApt, run, list); err != nil {
		t.Fatalf("missing apt-get must not fail install: %v", err)
	}
}

func TestUpgradeSecurityPackagesWithPropagatesFailure(t *testing.T) {
	apt := func(string) (string, error) { return "/usr/bin/apt-get", nil }
	boom := errors.New("apt failed")
	run := func(name string, args ...string) error { return boom }
	list := func() ([]byte, error) { return []byte("Listing...\n"), nil }
	if err := upgradeSecurityPackagesWith(apt, run, list); !errors.Is(err, boom) {
		t.Fatalf("err = %v, want %v", err, boom)
	}
}

func TestShouldRunInitialSecurityUpgrade(t *testing.T) {
	missing := filepath.Join(t.TempDir(), "config.enc")
	if !shouldRunInitialSecurityUpgrade(missing) {
		t.Fatal("missing config.enc must trigger initial upgrade")
	}
	if err := os.WriteFile(missing, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	if shouldRunInitialSecurityUpgrade(missing) {
		t.Fatal("existing config.enc must not trigger initial upgrade")
	}
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd go/installer && go test -run 'TestUpgradeSecurity|TestShouldRunInitial' ./...`
Expected: compile error (undefined functions).

- [ ] **Step 3: Implement in `go/installer/main.go`**

Near command helpers add:

```go
func runCmdStreaming(name string, args ...string) error {
	cmd := exec.Command(name, args...)
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	return cmd.Run()
}

func aptListUpgradable() ([]byte, error) {
	cmd := exec.Command("apt", "list", "--upgradable")
	cmd.Env = append(os.Environ(), "LC_ALL=C")
	return cmd.Output()
}

func shouldRunInitialSecurityUpgrade(configPath string) bool {
	_, err := os.Stat(configPath)
	return os.IsNotExist(err)
}

func upgradeSecurityPackages() error {
	return upgradeSecurityPackagesWith(exec.LookPath, runCmdStreaming, aptListUpgradable)
}

func upgradeSecurityPackagesWith(
	lookPath func(string) (string, error),
	run func(name string, args ...string) error,
	listOutput func() ([]byte, error),
) error {
	if _, err := lookPath("apt-get"); err != nil {
		printYellow(i18n.T("security.skip_no_apt"))
		return nil
	}
	printSkyBlue(i18n.T("security.running"))
	if err := run("apt-get", "update"); err != nil {
		return err
	}
	out, err := listOutput()
	if err != nil {
		return err
	}
	pkgs := securityUpgradePackages(string(out))
	if len(pkgs) == 0 {
		printGreen(i18n.T("security.none"))
		return nil
	}
	if err := run("apt-get", securityUpgradeInstallArgs(pkgs)...); err != nil {
		return err
	}
	printGreen(i18n.T("security.done", len(pkgs)))
	return nil
}
```

In `downloadAndDeployAegis()` make the first line:

```go
	if shouldRunInitialSecurityUpgrade(filepath.Join(installDir, "config.enc")) {
		if err := upgradeSecurityPackages(); err != nil {
			printRed(i18n.T("security.failed", err.Error()))
			return ""
		}
	}
```

(placed before `installDependencies()`).

- [ ] **Step 4: Add i18n keys to all three locales**

`go/installer/i18n/zh.json`:
```json
  "security.skip_no_apt": "提示: 未找到 apt-get，跳过系统安全更新",
  "security.running": "正在安装系统安全更新…",
  "security.none": "✓ 当前没有可用的安全更新",
  "security.done": "✓ 已安装 %d 个安全更新套件",
  "security.failed": "安装系统安全更新失败: %s",
```
`en.json`:
```json
  "security.skip_no_apt": "Warning: apt-get not found; skipping system security updates",
  "security.running": "Installing system security updates...",
  "security.none": "✓ No security updates available",
  "security.done": "✓ Installed %d security update packages",
  "security.failed": "Failed to install system security updates: %s",
```
`ja.json`:
```json
  "security.skip_no_apt": "注意: apt-get が見つかりません。システムのセキュリティ更新をスキップします",
  "security.running": "システムのセキュリティ更新をインストールしています…",
  "security.none": "✓ 利用可能なセキュリティ更新はありません",
  "security.done": "✓ %d 個のセキュリティ更新パッケージをインストールしました",
  "security.failed": "システムのセキュリティ更新のインストールに失敗しました: %s",
```

- [ ] **Step 5: Run tests to verify they pass**

Run: `cd go/installer && go test ./...`
Expected: PASS（含 i18n key parity）。

- [ ] **Step 6: Commit**

```bash
git add go/installer/main.go go/installer/main_test.go go/installer/i18n/zh.json go/installer/i18n/en.json go/installer/i18n/ja.json
git commit -m "feat(installer): apply security updates on first install"
```

---

### Task 3: 收尾時需要就重開機

**Files:**
- Modify: `go/installer/main.go`
- Modify: `go/installer/i18n/zh.json`, `go/installer/i18n/en.json`, `go/installer/i18n/ja.json`
- Test: `go/installer/main_test.go`

**Interfaces:**
- Consumes: 無
- Produces:
  - `const rebootRequiredFlagPath = "/var/run/reboot-required"`
  - `const rebootNoticeDelay = 10 * time.Second`
  - `func rebootIfNeeded(flagPath string, sleep func(time.Duration), reboot func() error)`
  - `func rebootIfRequired()`
  - 呼叫點：`installAegis()` 結尾、`finishDeploy()` 結尾（各自在最後一行 print 之後）。

- [ ] **Step 1: Write the failing tests** in `go/installer/main_test.go`

```go
func TestRebootIfNeededSkipsWhenFlagAbsent(t *testing.T) {
	called := false
	rebootIfNeeded(filepath.Join(t.TempDir(), "reboot-required"),
		func(time.Duration) { t.Fatal("must not sleep without flag") },
		func() error { called = true; return nil })
	if called {
		t.Fatal("must not reboot without flag")
	}
}

func TestRebootIfNeededRebootsWhenFlagPresent(t *testing.T) {
	flag := filepath.Join(t.TempDir(), "reboot-required")
	if err := os.WriteFile(flag, nil, 0o644); err != nil {
		t.Fatal(err)
	}
	var slept time.Duration
	reboots := 0
	rebootIfNeeded(flag,
		func(d time.Duration) { slept = d },
		func() error { reboots++; return nil })
	if slept != rebootNoticeDelay {
		t.Fatalf("slept = %v, want %v", slept, rebootNoticeDelay)
	}
	if reboots != 1 {
		t.Fatalf("reboots = %d, want 1", reboots)
	}
}

func TestRebootIfNeededSurvivesRebootError(t *testing.T) {
	flag := filepath.Join(t.TempDir(), "reboot-required")
	if err := os.WriteFile(flag, nil, 0o644); err != nil {
		t.Fatal(err)
	}
	rebootIfNeeded(flag, func(time.Duration) {}, func() error { return errors.New("boom") })
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd go/installer && go test -run 'TestRebootIfNeeded' ./...`
Expected: compile error (undefined `rebootIfNeeded` / `rebootNoticeDelay`).

- [ ] **Step 3: Implement in `go/installer/main.go`**

```go
const rebootRequiredFlagPath = "/var/run/reboot-required"

const rebootNoticeDelay = 10 * time.Second

func rebootIfNeeded(flagPath string, sleep func(time.Duration), reboot func() error) {
	if _, err := os.Stat(flagPath); err != nil {
		return
	}
	printYellow(i18n.T("reboot.required"))
	sleep(rebootNoticeDelay)
	if err := reboot(); err != nil {
		printYellow(i18n.T("reboot.failed", err.Error()))
	}
}

func rebootIfRequired() {
	rebootIfNeeded(rebootRequiredFlagPath, time.Sleep, func() error {
		return runCmdSilent("systemctl", "reboot")
	})
}
```

Append `rebootIfRequired()` as the last line of both `finishDeploy()` and `installAegis()` (after the final `printSkyBlue(i18n.T("install.manage_hint"))`).

- [ ] **Step 4: Add i18n keys to all three locales**

`zh.json`:
```json
  "reboot.required": "系统安全更新需要重启才能完成，10 秒后自动重启；请先保存上方 TOTP 密钥。",
  "reboot.failed": "提示: 自动重启失败，请手动重启: %s",
```
`en.json`:
```json
  "reboot.required": "Security updates require a reboot. Rebooting in 10 seconds; save your TOTP secret above first.",
  "reboot.failed": "Warning: automatic reboot failed; please reboot manually: %s",
```
`ja.json`:
```json
  "reboot.required": "セキュリティ更新を完了するには再起動が必要です。10 秒後に自動再起動します。上部の TOTP シークレットを保存してください。",
  "reboot.failed": "注意: 自動再起動に失敗しました。手動で再起動してください: %s",
```

- [ ] **Step 5: Run tests to verify they pass**

Run: `cd go/installer && go test ./...`
Expected: PASS.

- [ ] **Step 6: Commit**

```bash
git add go/installer/main.go go/installer/main_test.go go/installer/i18n/zh.json go/installer/i18n/en.json go/installer/i18n/ja.json
git commit -m "feat(installer): reboot after install when security updates require it"
```

---

### Task 4: 全量驗證與收尾檢查

**Files:**
- Verify only: `go/installer/...`（本任務不應新增/修改產品檔案；有問題回到對應 task 修）

**Interfaces:**
- Consumes: Task 1–3 全部
- Produces: 全綠的驗證結果與最終 commit 狀態

- [ ] **Step 1: 格式與靜態檢查**

Run:
```bash
cd go/installer && gofmt -l . && go vet ./...
```
Expected: `gofmt -l` 無輸出、`go vet` 退出碼 0。

- [ ] **Step 2: 全量 Go 測試**

Run:
```bash
cd go/installer && go test ./...
```
Expected: 全綠（含既有 175 tests + 新測試）。

- [ ] **Step 3: 確認未動 Rust 或其他無關檔案**

Run:
```bash
git diff main...HEAD --stat
```
Expected: 只有 `go/installer/main.go`、`go/installer/main_test.go`、三個 i18n json、spec/plan 文件。

- [ ] **Step 4: Final commit（若 Step 1-3 有修正才需要）**

```bash
git add -A && git commit -m "chore(installer): finalize initial security update verification"
```
