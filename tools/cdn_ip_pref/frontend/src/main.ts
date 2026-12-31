import { AppService } from "../bindings/github.com/youugiuhiuh/Wuthering_Waves_Private_Server/tools/cdn_ip_pref/index.js";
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

function setStatus(text: string) {
  $("status").textContent = text;
}

function setBusy(busy: boolean) {
  $<HTMLButtonElement>("dryRun").disabled = busy;
  $<HTMLButtonElement>("apply").disabled = busy;
  $<HTMLButtonElement>("rollback").disabled = busy;
  setStatus(busy ? "正在运行…" : "就绪");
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

function renderReport(report: string) {
  $("report").textContent = report || "尚未运行";
}

function renderResult(res: RunResult) {
  const lines: string[] = [];
  lines.push(`结果：${res.ok ? "成功" : "失败"}${res.dry_run ? "（仅测速，未写入 hosts）" : ""}`);
  if (res.error) lines.push(`错误：${res.error}`);
  if (res.decisions) {
    for (const d of res.decisions) {
      const base = d.baseline_ms == null ? "-" : `${d.baseline_ms.toFixed(1)}ms`;
      lines.push(`${d.domain}: ${d.action} -> ${d.candidate_ip ?? "-"} (base ${base}, cand ${d.candidate_ms.toFixed(1)}ms, ${d.note})`);
    }
  }
  if (res.entries && Object.keys(res.entries).length) {
    lines.push("hosts 计划：");
    for (const domain of Object.keys(res.entries).sort()) {
      lines.push(`  ${res.entries[domain]} ${domain}`);
    }
  }
  renderReport(lines.join("\n"));
}

async function loadState() {
  try {
    const st = await AppService.GetState();
    $("version").textContent = `Cloudflare 边缘 IP 优选 → hosts · v${st.version}`;
    $("configPath").textContent = st.configPath;
    $("hostsPath").textContent = st.hostsPath;
    $("backupPath").textContent = st.backupPath;
    $("logPath").textContent = st.configPath.replace(/config\.json$/, "cdn-ip-pref.log");
    showConfigError(st.configError);
    const c: any = st.config;
    $("domains").value = (c.domains ?? []).join("\n");
    for (const f of fields) {
      const el = $(f) as HTMLInputElement;
      if (f === "outbound_interface") {
        el.value = c[f] ?? "";
      } else {
        el.value = String(c[f] ?? "");
      }
    }
    for (const f of boolFields) {
      ($(f) as HTMLInputElement).checked = Boolean(c[f]);
    }
    $("ip_ranges").value = (c.ip_ranges ?? []).join("\n");
    renderReport(st.report);
    $("log").textContent = st.log || "暂无日志";
    if (st.running) setBusy(true);
    else if (!st.lastOk && st.lastError) setStatus(`上次失败：${st.lastError}`);
    else setStatus("就绪");
  } catch (err) {
    showConfigError(String(err));
  }
}

function collectConfig(): any {
  const cfg: any = {};
  cfg.domains = $("domains").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  for (const f of fields) {
    const raw = ($(f) as HTMLInputElement).value.trim();
    if (f === "outbound_interface") cfg[f] = raw;
    else if (f === "min_improvement_pct" || f === "min_improvement_ms" || f === "max_loss" || f === "max_latency_ms" || f === "auto_interval_hours") {
      cfg[f] = Number(raw);
    } else {
      cfg[f] = Number(raw);
    }
  }
  for (const f of boolFields) {
    cfg[f] = ($(f) as HTMLInputElement).checked;
  }
  cfg.ip_ranges = $("ip_ranges").value.split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
  cfg.probe_domain = "speed.cloudflare.com";
  return cfg;
}

async function save() {
  try {
    await AppService.SaveConfig(collectConfig());
    $("savedMsg").textContent = "已保存";
    showConfigError("");
    setTimeout(() => ($("savedMsg").textContent = ""), 1500);
    await loadState();
  } catch (err) {
    $("savedMsg").textContent = "";
    showConfigError(String(err));
  }
}

async function runTask(kind: "dry" | "apply" | "rollback") {
  setBusy(true);
  try {
    if (kind === "dry") {
      const res = await AppService.DryRun();
      renderResult(res);
    } else if (kind === "apply") {
      const res = await AppService.Apply();
      renderResult(res);
    } else {
      await AppService.Rollback();
      renderReport("hosts 已从备份恢复");
    }
  } catch (err) {
    showConfigError(String(err));
  } finally {
    setBusy(false);
    try {
      const st = await AppService.GetState();
      if (st.report) $("report").textContent = st.report;
      $("log").textContent = st.log || "暂无日志";
      if (st.lastError && !st.lastOk) showConfigError(st.lastError);
    } catch (_) { /* ignore */ }
  }
}

$("save").addEventListener("click", save);
$("dryRun").addEventListener("click", () => runTask("dry"));
$("apply").addEventListener("click", () => runTask("apply"));
$("rollback").addEventListener("click", () => runTask("rollback"));
$("refresh").addEventListener("click", loadState);

loadState();
