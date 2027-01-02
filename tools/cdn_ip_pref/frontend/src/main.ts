import { Events } from "@wailsio/runtime";
import { AppService } from "../bindings/github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/index.js";
import type { State } from "../bindings/github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/models.js";
import type { RunResult } from "../bindings/github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/internal/service/models.js";

const $ = <T extends HTMLElement>(id: string): T => {
  const el = document.getElementById(id);
  if (!el) throw new Error(`missing #${id}`);
  return el as T;
};

const fields = [
  "port", "max_workers", "max_candidates", "attempts", "max_latency_ms", "max_loss",
  "throughput_top", "candidates_per_domain", "download_bytes", "final_bytes", "final_rounds",
  "min_improvement_pct", "min_improvement_ms", "auto_interval_hours", "outbound_interface",
  "download_domain",
] as const;
const boolFields = ["download_test", "require_direct"] as const;
const mbFields = new Set<string>(["download_bytes", "final_bytes"]);
const textFields = new Set<string>(["outbound_interface", "download_domain"]);

interface ProgressData {
  stage?: string;
  percent?: number;
  message?: string;
  current?: number;
  total?: number;
}

let ownBusy = false;
let backgroundRunning = false;

function setStatus(text: string, cls = "") {
  const el = $("status");
  el.textContent = text;
  el.className = `pill ${cls}`.trim();
}

function updateBusyUI() {
  const busy = ownBusy || backgroundRunning;
  $<HTMLButtonElement>("dryRun").disabled = busy;
  $<HTMLButtonElement>("apply").disabled = busy;
  $<HTMLButtonElement>("rollback").disabled = busy;
  if (ownBusy) setStatus("正在运行…", "busy");
  else if (backgroundRunning) setStatus("后台定时任务运行中…", "busy");
  else setStatus("就绪", "ok");
}

function setBusy(busy: boolean) {
  ownBusy = busy;
  updateBusyUI();
}

function showConfigError(msg: string, kind: "error" | "info" = "error") {
  const el = $("configError");
  if (msg) {
    el.textContent = msg;
    el.className = `banner ${kind}`;
    el.setAttribute("role", kind === "info" ? "status" : "alert");
  } else {
    el.textContent = "";
    el.className = "banner error hidden";
    el.setAttribute("role", "alert");
  }
}

function isRunConflict(err: unknown): boolean {
  const text = String(err);
  return text.includes("已有一次运行正在进行中") || text.includes("another run is already in progress");
}

function renderProgress(p: ProgressData) {
  const stage = p.stage || "就绪";
  let pct = Number(p.percent || 0);
  if (!Number.isFinite(pct)) pct = 0;
  pct = Math.max(0, Math.min(100, pct));
  $("progressStage").textContent = stage;
  $("progressPct").textContent = `${Math.round(pct)}%`;
  $("progressMsg").textContent = p.message || "";
  $("progressFill").style.width = `${pct}%`;
  const bar = $("progressBar");
  bar.setAttribute("aria-valuenow", String(Math.round(pct)));
  bar.setAttribute("aria-valuetext", `${stage} ${Math.round(pct)}%`);
  bar.classList.toggle("error", stage === "失败");
  bar.classList.toggle("done", stage === "完成" || stage === "回滚" || (pct >= 100 && stage !== "失败"));
}

function truncatePath(full: string, max = 36): string {
  if (!full || full.length <= max) return full;
  const sep = full.includes("\\") ? "\\" : "/";
  const parts = full.split(/[\\/]/).filter(Boolean);
  if (parts.length < 2) return full;
  const tail = parts.slice(-2).join(sep);
  const ellipsis = "…";
  const headBudget = max - tail.length - sep.length * 2 - ellipsis.length;
  if (headBudget < 4) return `${sep}${ellipsis}${sep}${tail}`;
  let head = full.slice(0, headBudget);
  const cut = Math.max(head.lastIndexOf("\\"), head.lastIndexOf("/"));
  if (cut > 3) head = head.slice(0, cut);
  head = head.replace(/[\\/]+$/, "");
  return `${head}${sep}${ellipsis}${sep}${tail}`;
}

function setPath(id: string, value: string) {
  const el = $(id);
  el.dataset.full = value || "";
  el.textContent = truncatePath(value || "");
  el.title = value || "";
}

function renderOverview(st: State) {
  const decisions = st.result?.decisions ?? [];
  const primary = decisions.find((d) => Boolean(d.candidate_ip)) ?? decisions[0];
  const hosts = st.hostsEntries ?? {};
  const hrefIp = primary?.candidate_ip || Object.values(hosts).find(Boolean) || "";
  $("bestIp").textContent = hrefIp || "—";
  if (primary && primary.candidate_ip) {
    $("bestIpSub").textContent = primary.domain;
  } else if (hrefIp) {
    $("bestIpSub").textContent = "来自当前 hosts";
  } else {
    $("bestIpSub").textContent = "尚未运行";
  }
  $("bestColo").textContent = primary?.colo || "—";
  $("bestLatency").textContent = primary && primary.candidate_ms > 0 ? `${primary.candidate_ms.toFixed(1)} ms` : "—";
  const speed = primary?.speed_mbps || 0;
  if (!primary) {
    $("bestSpeed").textContent = "—";
  } else if (speed > 0) {
    $("bestSpeed").textContent = `${speed.toFixed(2)} MB/s`;
  } else {
    $("bestSpeed").textContent = st.config?.download_test ? "—" : "延迟排序";
  }
  $("lastRunAt").textContent = st.lastRunAt ? `上次运行：${st.lastRunAt}` : "上次运行：—";
}

function renderHosts(st: State) {
  const box = $("hostsView");
  box.textContent = "";
  const entries = st.hostsEntries ?? {};
  const configured = st.config?.domains ?? [];
  const domains = Array.from(new Set([...configured, ...Object.keys(entries)])).sort();
  if (domains.length === 0) {
    const empty = document.createElement("p");
    empty.className = "host-empty";
    empty.textContent = "尚未配置域名";
    box.appendChild(empty);
    return;
  }
  for (const domain of domains) {
    const row = document.createElement("div");
    row.className = "host-row";
    const domainEl = document.createElement("code");
    domainEl.className = "host-domain";
    domainEl.textContent = domain;
    const arrow = document.createElement("span");
    arrow.className = "host-arrow";
    arrow.textContent = "→";
    arrow.setAttribute("aria-hidden", "true");
    const mapped = entries[domain];
    const ipEl = document.createElement("code");
    ipEl.className = mapped ? "host-ip" : "host-ip unmapped";
    ipEl.textContent = mapped || "—";
    const stateEl = document.createElement("span");
    stateEl.className = `badge ${mapped ? "badge-switch" : "badge-keep"} host-state`;
    stateEl.textContent = mapped ? "已生效" : "未写入";
    row.append(domainEl, arrow, ipEl, stateEl);
    box.appendChild(row);
  }
}

const ACTION_LABELS: Record<string, string> = {
  switch: "切换",
  keep: "保持",
  return_dns: "交还 DNS",
  skip_429: "跳过（429）",
};

const TASK_STATE_LABELS: Record<string, string> = {
  active: "运行中",
  waiting: "等待中",
  elapsed: "已过期",
  inactive: "未激活",
  failed: "失败",
  dead: "未加载",
  installed: "已安装",
};

function translateTaskState(state: string): string {
  return TASK_STATE_LABELS[state] || state || "就绪";
}

function translateNote(note: string): string {
  if (!note) return "—";
  const exact: Record<string, string> = {
    "already best": "已是最优",
    "baseline not beaten by threshold": "未达到切换阈值",
    "no usable candidate": "无可用候选",
    "baseline 429; keep old": "基线 429，保留旧映射",
    "site rate limited (429 x2)": "站点限流（连续 429 两次）",
    "recheck measurement invalid": "复核测量无效",
    "recheck did not beat threshold": "复核未达到切换阈值",
    "hosts mapping missing; write best candidate": "受管区块缺失，写入最佳候选",
  };
  if (exact[note]) return exact[note];
  const restricted = /^edge IP restricted \((.+)\)$/.exec(note);
  if (restricted) return `边缘 IP 受限（${restricted[1]}）`;
  return note;
}

function renderDecisionTable(res: RunResult | null | undefined) {
  const body = $("decisionBody");
  body.textContent = "";
  if (!res || !res.decisions || res.decisions.length === 0) {
    const tr = document.createElement("tr");
    const td = document.createElement("td");
    td.colSpan = 6;
    td.className = "empty";
    td.textContent = res && res.error ? `失败：${res.error}` : "尚未运行";
    tr.appendChild(td);
    body.appendChild(tr);
    return;
  }
  for (const d of res.decisions) {
    const tr = document.createElement("tr");
    const cells = [
      d.domain,
      "",
      d.candidate_ip || "-",
      d.baseline_ip ? `${d.baseline_ip}${d.baseline_ms != null ? ` (${d.baseline_ms.toFixed(1)}ms)` : ""}` : "-",
      `${d.candidate_ms.toFixed(1)}ms`,
      translateNote(d.note || ""),
    ];
    cells.forEach((text, i) => {
      const td = document.createElement("td");
      if (i === 1) {
        const badge = document.createElement("span");
        badge.className = `badge badge-${d.action}`;
        badge.textContent = ACTION_LABELS[d.action] || d.action;
        td.appendChild(badge);
      } else {
        td.textContent = text;
      }
      if (i === 2 || i === 3) td.className = "mono";
      tr.appendChild(td);
    });
    body.appendChild(tr);
  }
}

function renderEntries(entries: { [key: string]: string | undefined } | null | undefined) {
  const box = $("entries");
  box.textContent = "";
  if (!entries) return;
  for (const domain of Object.keys(entries).sort()) {
    const chip = document.createElement("span");
    chip.className = "entry-chip";
    chip.textContent = `${entries[domain]}  ${domain}`;
    box.appendChild(chip);
  }
}

function renderResult(res: RunResult | null | undefined) {
  renderDecisionTable(res);
  renderEntries(res?.entries);
  if (!res) return;
  const lines: string[] = [];
  lines.push(`结果：${res.ok ? "成功" : "失败"}${res.dry_run ? "（仅测速，未写入 hosts）" : ""}`);
  if (res.error) lines.push(`错误：${res.error}`);
  if (res.duration_ms) lines.push(`耗时：${(res.duration_ms / 1000).toFixed(1)}s`);
  const reportEl = $("report");
  if (lines.length > 1) {
    reportEl.textContent = lines.join("\n");
    reportEl.classList.remove("hidden");
  } else {
    reportEl.classList.add("hidden");
  }
}

function formatMB(bytes: number): string {
  if (!Number.isFinite(bytes)) return "";
  const mb = bytes / 1_000_000;
  return Number.isInteger(mb) ? String(mb) : String(Number(mb.toFixed(3)));
}

function fillConfigForm(c: any) {
  $("domains").value = (c.domains ?? []).join("\n");
  for (const f of fields) {
    const el = $(f) as HTMLInputElement;
    if (textFields.has(f)) el.value = c[f] ?? "";
    else if (mbFields.has(f)) el.value = formatMB(Number(c[f] ?? 0));
    else el.value = String(c[f] ?? "");
  }
  for (const f of boolFields) ($(f) as HTMLInputElement).checked = Boolean(c[f]);
  $("ip_ranges").value = (c.ip_ranges ?? []).join("\n");
}

function applyState(st: State) {
  $("version").textContent = `v${st.version}`;
  setPath("configPath", st.configPath);
  setPath("hostsPath", st.hostsPath);
  setPath("backupPath", st.backupPath);
  setPath("logPath", st.configPath.replace(/config\.json$/, "cdn-ip-pref.log"));
  $("outbound").textContent = st.outbound || st.outboundError || "未知";
  $("outbound").style.color = st.outboundError ? "var(--outbound-error)" : "";
  showConfigError(st.configError);
  const c: any = st.config;
  fillConfigForm(c);
  if (st.progress) renderProgress(st.progress);
  renderOverview(st);
  renderHosts(st);
  renderResult(st.result);
  $("log").textContent = st.log || "暂无日志";
  if (st.running) setBusy(true);
  else {
    setBusy(false);
    if (backgroundRunning) setStatus("后台定时任务运行中…", "busy");
    else if (st.lastError && !st.lastOk) setStatus(`上次失败：${st.lastError}`, "err");
    else setStatus("就绪", "ok");
  }
}

async function loadState() {
  try {
    const st = await AppService.GetState();
    applyState(st);
    if (st.configError) showConfigError(st.configError);
    else if (backgroundRunning) showConfigError("后台定时任务正在运行，请等待完成后再试", "info");
    else if (st.lastError && !st.lastOk) showConfigError(st.lastError);
  } catch (err) {
    showConfigError(String(err));
    setStatus("加载失败", "err");
  }
}

async function pollBackgroundRun() {
  try {
    const bg = await AppService.IsBackgroundRunning();
    if (bg !== backgroundRunning) {
      backgroundRunning = bg;
      updateBusyUI();
      if (bg) {
        showConfigError("后台定时任务正在运行，请等待完成后再试", "info");
      } else {
        if ($("configError").classList.contains("info")) showConfigError("");
        await loadState();
      }
    }
  } catch (_) { /* ignore polling errors */ }
}

function collectConfig(): any {
  const cfg: any = {};
  cfg.domains = $("domains").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  for (const f of fields) {
    const raw = ($(f) as HTMLInputElement).value.trim();
    if (textFields.has(f)) cfg[f] = raw;
    else if (mbFields.has(f)) cfg[f] = Math.round(Number(raw) * 1_000_000);
    else cfg[f] = Number(raw);
  }
  for (const f of boolFields) cfg[f] = ($(f) as HTMLInputElement).checked;
  cfg.ip_ranges = $("ip_ranges").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  return cfg;
}

async function save() {
  $("savedMsg").textContent = "";
  try {
    await AppService.SaveConfig(collectConfig());
    $("savedMsg").textContent = "已保存";
    showConfigError("");
    setTimeout(() => ($("savedMsg").textContent = ""), 1600);
    await loadState();
  } catch (err) {
    showConfigError(String(err));
    return;
  }
  $("schedulerMsg").textContent = "";
  try {
    await AppService.SyncSchedule();
    await refreshScheduler();
  } catch (err) {
    showConfigError(String(err));
    $("schedulerMsg").textContent = `定时任务授权失败：${String(err)}`;
  }
}

async function runTask(kind: "dry" | "apply" | "rollback") {
  setBusy(true);
  showConfigError("");
  renderProgress({ stage: kind === "rollback" ? "回滚" : "准备", percent: 0, message: "启动中…" });
  try {
    if (kind === "dry") {
      const res = await AppService.DryRun();
      renderResult(res);
      renderProgress(res.ok
        ? { stage: "完成", percent: 100, message: `仅测速完成，共 ${Object.keys(res.entries || {}).length} 条计划` }
        : { stage: "失败", percent: 100, message: res.error });
    } else if (kind === "apply") {
      const res = await AppService.Apply();
      renderResult(res);
      renderProgress(res.ok
        ? { stage: "完成", percent: 100, message: `已写入 ${Object.keys(res.entries || {}).length} 条 hosts 映射` }
        : { stage: "失败", percent: 100, message: res.error });
    } else {
      await AppService.Rollback();
      renderProgress({ stage: "回滚", percent: 100, message: "hosts 已从备份恢复" });
    }
  } catch (err) {
    if (isRunConflict(err)) {
      backgroundRunning = true;
      updateBusyUI();
      showConfigError("后台定时任务正在运行，请等待完成后再试", "info");
      void pollBackgroundRun();
    } else {
      showConfigError(String(err));
      renderProgress({ stage: "失败", percent: 100, message: String(err) });
    }
  } finally {
    setBusy(false);
    await loadState();
  }
}

function renderSchedulerStatus(st: any) {
  const auto = $<HTMLInputElement>("autostart");
  auto.checked = Boolean(st?.autostartEnabled);
  auto.disabled = !st?.autostartSupported;
  $("autostartDetail").textContent = st?.autostartDetail || "";
  const box = $("schedulerStatus");
  box.textContent = "";
  const addRow = (label: string, value: string) => {
    const row = document.createElement("div");
    row.className = "sched-row";
    const l = document.createElement("span");
    l.className = "sched-label";
    l.textContent = label;
    const v = document.createElement("span");
    v.className = "sched-value";
    v.textContent = value;
    row.append(l, v);
    box.appendChild(row);
  };
  if (!st?.taskSupported) {
    addRow("后台定时任务", "当前平台不支持");
    return;
  }
  const interval = Number(st.taskIntervalHours || 0);
  const intervalText = interval > 0 ? `每 ${Number(interval.toFixed(3))} 小时` : "未设置间隔";
  addRow("后台定时任务", st.taskInstalled
    ? `已安装（${translateTaskState(st.taskState)}，${intervalText}）`
    : "未安装（设置自动更新间隔 > 0 并保存后安装）");
  let copyState = "不存在";
  if (st.protectedCopyExists) copyState = st.protectedCopyMatches ? "已同步" : "与当前 exe 不一致，建议同步";
  addRow("受保护副本", `${st.protectedExe || "—"}（${copyState}）`);
  addRow("下次计划运行", st.nextRunAt || "—");
  const lastResult = String(st.taskLastResult || "").trim();
  const lastResultText = !lastResult ? "" : /^(0|0x0|success)$/i.test(lastResult) ? "成功" : `失败（${lastResult}）`;
  addRow("上次定时运行", st.taskLastRunAt ? `${st.taskLastRunAt}${lastResultText ? `（${lastResultText}）` : ""}` : "—");
}

async function refreshScheduler() {
  try {
    const st = await AppService.GetSchedulerStatus();
    renderSchedulerStatus(st);
  } catch (err) {
    $("schedulerStatus").textContent = `检测失败：${String(err)}`;
  }
}

function setupSchedulerControls() {
  $<HTMLInputElement>("autostart").addEventListener("change", async (ev) => {
    const el = ev.target as HTMLInputElement;
    const desired = el.checked;
    el.disabled = true;
    try {
      await AppService.SetAutostart(desired);
      $("schedulerMsg").textContent = desired ? "已注册开机自启动" : "已关闭开机自启动";
    } catch (err) {
      el.checked = !desired;
      $("schedulerMsg").textContent = `设置开机自启动失败：${String(err)}`;
    } finally {
      await refreshScheduler();
    }
  });
  $("syncCopy").addEventListener("click", async () => {
    $("schedulerMsg").textContent = "正在请求系统授权并同步受保护副本…";
    try {
      await AppService.SyncProtectedCopy();
      $("schedulerMsg").textContent = "受保护副本已同步";
    } catch (err) {
      $("schedulerMsg").textContent = `同步失败：${String(err)}`;
    }
    await refreshScheduler();
  });
  $("refreshScheduler").addEventListener("click", () => {
    void refreshScheduler();
  });
}

function setupTabs() {
  const entries = [
    { tab: $<HTMLButtonElement>("tab-results"), panel: $("panel-results") },
    { tab: $<HTMLButtonElement>("tab-settings"), panel: $("panel-settings") },
  ];
  const select = (index: number, focus = false) => {
    entries.forEach((entry, i) => {
      const selected = i === index;
      entry.tab.setAttribute("aria-selected", String(selected));
      entry.tab.tabIndex = selected ? 0 : -1;
      entry.panel.classList.toggle("hidden", !selected);
      if (selected && focus) entry.tab.focus();
    });
    if (index === 1) void refreshScheduler();
  };
  entries.forEach((entry, i) => {
    entry.tab.addEventListener("click", () => select(i));
    entry.tab.addEventListener("keydown", (ev) => {
      if (ev.key !== "ArrowLeft" && ev.key !== "ArrowRight") return;
      ev.preventDefault();
      const next = (i + (ev.key === "ArrowRight" ? 1 : entries.length - 1)) % entries.length;
      select(next, true);
    });
  });
}

function pathToast(msg: string) {
  const toast = $("pathToast");
  toast.textContent = msg;
  setTimeout(() => {
    if (toast.textContent === msg) toast.textContent = "";
  }, 1800);
}

async function copyText(text: string, btn: HTMLButtonElement) {
  try {
    await navigator.clipboard.writeText(text);
  } catch (_) {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.select();
    document.execCommand("copy");
    ta.remove();
  }
  btn.classList.add("copied");
  pathToast("路径已复制");
  setTimeout(() => btn.classList.remove("copied"), 1200);
}

function setupPathActions() {
  document.querySelectorAll<HTMLButtonElement>("button[data-copy]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const el = $(btn.dataset.copy || "");
      void copyText(el.dataset.full || el.textContent || "", btn);
    });
  });
  document.querySelectorAll<HTMLButtonElement>("button[data-reveal]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const el = $(btn.dataset.reveal || "");
      const full = el.dataset.full || el.textContent || "";
      try {
        await AppService.RevealPath(full);
        pathToast("已打开所在文件夹");
      } catch (err) {
        pathToast(`无法打开：${String(err)}`);
      }
    });
  });
}

Events.On("cdn:progress", (ev: any) => {
  const data: ProgressData = ev?.data ?? ev ?? {};
  renderProgress(data);
  if (data.stage === "准备") setBusy(true);
  else if (data.stage === "失败") setBusy(false);
  else if ((data.stage === "完成" || data.stage === "回滚") && Number(data.percent || 0) >= 100) setBusy(false);
  else if (data.stage === "回滚") setBusy(true);
});

Events.On("cdn:report", async (ev: any) => {
  const data = ev?.data ?? ev ?? {};
  setBusy(false);
  if (data.report) $("log").textContent = `${data.report}\n\n${$("log").textContent}`.slice(0, 64 * 1024);
  try {
    await loadState();
  } catch (_) { /* ignore */ }
});

setupTabs();
setupPathActions();
setupSchedulerControls();
$("save").addEventListener("click", save);
$("resetDefaults").addEventListener("click", async () => {
  $("savedMsg").textContent = "";
  try {
    fillConfigForm(await AppService.DefaultConfig());
    $("savedMsg").textContent = "已填入默认值，点保存生效";
  } catch (err) {
    showConfigError(String(err));
  }
});
$("dryRun").addEventListener("click", () => runTask("dry"));
$("apply").addEventListener("click", () => runTask("apply"));
$("rollback").addEventListener("click", () => runTask("rollback"));
$("refresh").addEventListener("click", loadState);

loadState();
void refreshScheduler();
void pollBackgroundRun();
setInterval(() => {
  void pollBackgroundRun();
}, 1500);
