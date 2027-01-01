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
] as const;
const boolFields = ["download_test", "require_direct"] as const;

interface ProgressData {
  stage?: string;
  percent?: number;
  message?: string;
  current?: number;
  total?: number;
}

function setStatus(text: string, cls = "") {
  const el = $("status");
  el.textContent = text;
  el.className = `pill ${cls}`.trim();
}

function setBusy(busy: boolean) {
  $<HTMLButtonElement>("dryRun").disabled = busy;
  $<HTMLButtonElement>("apply").disabled = busy;
  $<HTMLButtonElement>("rollback").disabled = busy;
  if (busy) setStatus("正在运行…", "busy");
  else setStatus("就绪", "ok");
}

function showConfigError(msg: string) {
  const el = $("configError");
  if (msg) {
    el.textContent = msg;
    el.classList.remove("hidden");
  } else {
    el.classList.add("hidden");
  }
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
      d.note || "",
    ];
    cells.forEach((text, i) => {
      const td = document.createElement("td");
      if (i === 1) {
        const badge = document.createElement("span");
        badge.className = `badge ${d.action}`;
        badge.textContent = d.action;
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

function applyState(st: State) {
  $("version").textContent = `v${st.version}`;
  $("configPath").textContent = st.configPath;
  $("hostsPath").textContent = st.hostsPath;
  $("backupPath").textContent = st.backupPath;
  $("logPath").textContent = st.configPath.replace(/config\.json$/, "cdn-ip-pref.log");
  $("outbound").textContent = st.outbound || st.outboundError || "未知";
  $("outbound").style.color = st.outboundError ? "var(--outbound-error)" : "";
  showConfigError(st.configError);
  const c: any = st.config;
  $("domains").value = (c.domains ?? []).join("\n");
  for (const f of fields) {
    const el = $(f) as HTMLInputElement;
    if (f === "outbound_interface") el.value = c[f] ?? "";
    else el.value = String(c[f] ?? "");
  }
  for (const f of boolFields) ($(f) as HTMLInputElement).checked = Boolean(c[f]);
  $("ip_ranges").value = (c.ip_ranges ?? []).join("\n");
  if (st.progress) renderProgress(st.progress);
  renderResult(st.result);
  $("log").textContent = st.log || "暂无日志";
  if (st.running) setBusy(true);
  else {
    setBusy(false);
    if (st.lastError && !st.lastOk) setStatus(`上次失败：${st.lastError}`, "err");
    else setStatus("就绪", "ok");
  }
}

async function loadState() {
  try {
    applyState(await AppService.GetState());
  } catch (err) {
    showConfigError(String(err));
    setStatus("加载失败", "err");
  }
}

function collectConfig(): any {
  const cfg: any = {};
  cfg.domains = $("domains").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  for (const f of fields) {
    const raw = ($(f) as HTMLInputElement).value.trim();
    if (f === "outbound_interface") cfg[f] = raw;
    else cfg[f] = Number(raw);
  }
  for (const f of boolFields) cfg[f] = ($(f) as HTMLInputElement).checked;
  cfg.ip_ranges = $("ip_ranges").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  cfg.probe_domain = "speed.cloudflare.com";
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
    showConfigError(String(err));
    renderProgress({ stage: "失败", percent: 100, message: String(err) });
  } finally {
    setBusy(false);
    try {
      const st = await AppService.GetState();
      $("log").textContent = st.log || "暂无日志";
      if (st.configError) showConfigError(st.configError);
      else if (st.lastError && !st.lastOk) showConfigError(st.lastError);
    } catch (_) { /* ignore */ }
  }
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

$("save").addEventListener("click", save);
$("dryRun").addEventListener("click", () => runTask("dry"));
$("apply").addEventListener("click", () => runTask("apply"));
$("rollback").addEventListener("click", () => runTask("rollback"));
$("refresh").addEventListener("click", loadState);

loadState();
