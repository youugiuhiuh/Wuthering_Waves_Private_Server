# RPRX "Wild Path" (野路子) — Closing Report

> **Status:** investigation closed. Mechanism unknown and unknowable from public data.
> **Date:** 2026-12-04
> **Scope:** intelligence research only — no code change, no runtime dependency.
> **Source corpus (not in this repo):** `/home/ub/Dark/rprx-archive/`
> — `rprx_merged.jsonl` (11,090 GitHub items) + `tg_rprx.jsonl` (3,080 Telegram messages)
> + `NOTES.md` (full record, §1–§9).
> **Papers:** 14 on `gfw.report`; 13 read, `usenixsecurity26` not yet published.

## Why this document exists

Repeated analysis kept re-deriving the same conclusions and re-retracting them. This file
freezes the result so the question is not reopened: **what is the private technique RPRX
says he has used daily for 3.7 years, and which he refuses to publish?**

Short answer: it is a *structural blind spot*, not a protocol design. It is known only to him,
and it is deliberately shaped so that describing it destroys it.

**Corpus exhausted:** 11,090 GitHub items (58 repos, 2020-04-08 → 2026-12-02, 2,448 threads)
+ 3,080 `projectXtls` Telegram messages (id 3 → 3624, read message-by-message by 8 parallel
workers, no sampling). Combined: 14,170 items.

## 1. The decisive line

> **[3600]** 「REALITY 1024 说过我发现了一个**野路子**，但不适合公开方法、只能自用，**其实这个方法一点就透**。」

This is the only sentence in the entire corpus that characterises the thing at all.
"一点就透" (once you see it, it's obvious) explains the 3.7-year silence: **describing it
would publish it.** It is ~6 mentions across 14,170 items, every one of them a refusal.

## 2. Terminology — now settled

Previously conflated; the exhaustive read separates them cleanly.

| Term | His definition | Evidence | Status |
|---|---|---|---|
| **魔法** (magic) | "把任何能访问的东西变成隧道" / "把代理请求转为文件上传到 OneDrive…任何有境内外同步的服务都可以被滥用" | `[1449]` `[1107]` | = the **XDRIVE family**, published 2026-02 |
| **杀手锏** (killer move) | Used loosely: "比如 REALITY、XTLS，或者…比如 XDRIVE、XHTTP" | `[2883]` | colloquial, not specific |
| **野路子** (wild path) | "只能自用" / "一点就透" | `[3600]` | **← this is A** |

**Consequence: A ≠ 魔法.** The magic is XDRIVE-class and is public.

## 3. Falsification set — what A is **not**

Every row below has a primary-source quote or a measured result. This is the durable output
of the investigation.

| # | Ruled out | Evidence |
|:-:|---|---|
| 1 | XDRIVE / XHTTP / REALITY variant | public; he classifies them separately |
| 2 | First-packet popcount shaping | USENIX Sec'23 §8.2, released on SS-rust/SS-android **2022-10**, adopted by a large service **2023-01** |
| 3 | Fake TLS / printable prefix | USENIX Sec'23 §8.1, adopted by zonyitoo / Xiaokang Wang / nekohasekai from **2022-01** |
| 4 | base64-encode everything | Sec'23 App.A: "easy to detect… could simply base64-decode" |
| 5 | Fully-random outer appearance | `[1172]` "在 GFW 看来全随机数就等于翻墙"; `[201]` "全随机数就是最大的特征"; `[1426]` "任何人搭个 OpenGFW 就能把全随机数协议给识别了" |
| 6 | Timing / packet-length shaping | `#7536` reply: classified as known pattern, deprioritised, "要么有特征要么严重牺牲效率" |
| 7 | Borrowing third-party services | = 魔法 = XDRIVE, public; vendors patch (Zoom TURN already patched) |
| 8 | Encrypted-IP / on-path node relaying | `#2230` proposal; explicitly **not implemented** — 2025-03-07 "没实践是因为这需要运营商的配合，但这一点几乎无法做到"; `[3451]` "未必有境外 ISP 愿意配合，不好推动" |
| 9 | Cross-border leased line | individual cannot obtain; zero business-registration traces in 14,170 items |
| 10 | Regional whitelist borrowing | whitelist is **CIDR + SNI pair matching** (`[1446]`), and he states IP whitelists are unaffordable; `[1428]` "IP 白名单精确维护的成本高" |
| 11 | Seed-as-implementation | Vision already accepts arbitrary padding in code; Seed has been a draft PR since 2024-04 (`#3260`, closed) and `#5102` is **still draft**, 2026-11 |

## 4. Ten GFW judgments worth keeping (from the exhaustive TG read)

These are more concrete than anything in his published docs, and directly usable for
one's own threat model.

| id | Content |
|---|---|
| `[3294]` | GFW can **fork a packet and forward it to a guessed website** to confirm the destination with 100% certainty, exploiting QUIC connection migration. His suggested mitigation: "至少得用 PSK XOR 一下内层 QUIC 的密文部分" |
| `[3081]` | Escalation order: TLS ClientHello fingerprint → traffic shape → SNI → self-signed cert → TCP connection count → **SNI whitelist** |
| `[2352]` | Leak-informed plan: kill IP, punish /24, block ASN on detection; real path is "**先上白名单 SNI，再上白名单 IP**" |
| `[3493]` | **Fujian (Fuzhou, Quanzhou), Jiangsu, Zhejiang**: some carriers may apply SNI whitelist filtering to outbound TLS |
| `[2861]` | GFW **can detect self-signed certificates** and may either block outright or keep the connection for MITM; counter-intuitive conclusion: "**其实封了更好**" — being kept is the honeypot case |
| `[2284]`–`[2286]` | "我之前说直接白名单，一群人嘲讽我" → "先是非白名单直接 QOS 丢包，**慢慢过渡到白名单**" |
| `[1633]` | His scoring model: popular proxy hosting range **+50**; non-443 "装得太假" **+20** |
| `[1590]` | XDRIVE mechanism: "**中转机器上并不存在 Xray**", "**境外主动连上境内**" — still a "gfw 盲区" |
| `[1029]` | Leak-established facts: root-cert MITM of TLS; plaintext-HTTP analysis/injection; provincial firewalls exist; **GFW has long tracked individual circumvention users without necessarily blocking them** |
| `[3309]` | "安全部门特意不碰 SS，因为数据可以在传输过程中轻松截获" — SS is deliberately left alive as a collection channel |

## 5. Why the investigation ends here

1. **The corpus is exhausted.** Fourteen-thousand-plus items, read exhaustively (GitHub by
   GraphQL backfill, Telegram message-by-message). Nothing about the mechanism is described.
2. **It is designed to defeat exactly this analysis.** His own method: "GFW 没行动我也
   不想过早行动… 有针对的行动才会有更大的优势，不然你就成为被针对的那个了" (`[1026]`).
   A thing kept secret *because* publication kills it is not recoverable from its author's text.
3. **"会被精准定位" was never about traffic fingerprints.** It means **being identified as a
   person**: "更别说 GFW 还有个人案底机制（积至泄露实锤）" (`[3624]`, `[1029]`). This
   corrects an assumption used earlier in §5.5.
4. **The remaining unknown is structural, not effort-bound.** No further reading of his
   writing can close it. Only a new utterance from him could, and he has been disciplined
   about this for 3.7 years.

**Final position:** A = the "野路子", a self-use-only, self-revealing-once-described trick,
almost certainly a structural blind spot rather than a protocol design. Its mechanism is
**unknown and, from public data, unknowable.**

## 6. Method notes (what went wrong, recorded so it is not repeated)

- Read 9 of gfw.report's publications and reported them as "the papers"; the site actually
  lists 14 (sitemap 13 + `ccs26`, which the sitemap omits). Discovered only when challenged.
- Ran five hypothesis cycles (popcount → timing → IP whitelist → encrypted-IP → wild path),
  each dressed with probability tables. Those numbers were noise; several have already been
  retracted above.
- 3,080 Telegram messages sat unread in the archive for most of the session, while GitHub
  was searched repeatedly. The decisive quotes (`[3600]`, `[1029]`, `[1026]`, `[2230]`,
  `[2059]`) were all in that unread half.
- **Lesson:** enumerate the corpus first, read primaries in full, and do not attach
  percentages to things that cannot be measured.

## 7. Artifacts

| Path | Content |
|---|---|
| `/home/ub/Dark/rprx-archive/NOTES.md` | full record, §1–§9 (this file is §9) |
| `/home/ub/Dark/rprx-archive/rprx_merged.jsonl` | 11,090 GitHub items |
| `/home/ub/Dark/rprx-archive/tg_rprx.jsonl` | 3,080 `projectXtls` messages |
| `/tmp/xtls_chunks/part1..8.txt` | the 3,080 messages, chunked for parallel reading |
| `subagent-artifacts/*_delegate_output.md` | 8 per-chunk reports (message ids 3–3624) |
| `/tmp/gfw/` | 13 read papers as PDF + `pdftotext -raw`, indexed in XERJ under prefix `gfw` |

> `/tmp` paths are ephemeral; regenerate with `xerj autoindex /tmp/gfw --prefix gfw` and by
> re-chunking `tg_rprx.jsonl` (see `NOTES.md` §9.7).

---

**gfw.report publication inventory (14 items, current as of 2026-12):**
`foci20_dns`, `foci23`, `foci25`, `foci26a`, `foci26b`, `imc20`, `ndss25`, `pets26a`,
`pets26b`, `sp25`, `usenixsecurity23`, `usenixsecurity25`, `ccs26` — all read;
`usenixsecurity26` — listed in sitemap, page returns 404, **not yet published**.
