#!/usr/bin/env bash
# server-acceptance.sh
# 部署后自动验收：服务健康 + aegis CLI 输出可解析，可选防火墙账本故障注入。
# 以 root 在服务器上运行；替代人工在 TG 里点按钮逐项确认。
#
# 用法:
#   sudo bash scripts/server-acceptance.sh                # 只跑 smoke，不动服务/防火墙
#   sudo bash scripts/server-acceptance.sh --injection    # 追加 6 项账本故障注入
#   sudo bash scripts/server-acceptance.sh --injection --no-restart
#   sudo bash scripts/server-acceptance.sh --service wwps-aegis
#
#   AEGIS_BIN=/path/to/aegis 覆盖二进制路径（默认 /etc/wwps/aegis/aegis）
#
# 风险（仅 --injection）:
#   - 会重启 wwps-aegis（默认；--no-restart 可跳过，但只适用于已知刚重启过的场景）
#   - 会临时删除/改写 /etc/wwps/aegis/firewall_owned.json，并增删 24444 与
#     24000-24009/udp 防火墙端口；退出时 trap 恢复账本并移除这些测试端口
#   - 需要 firewalld 正在运行；不满足时 injection 整体 SKIP，不算失败
#
# 退出码: 0 = 全部通过/跳过；1 = 存在 FAIL。
#
# set -u 但不用 set -e：单项失败要继续跑完，最后统一汇总。

set -uo pipefail

AEGIS_BIN="${AEGIS_BIN:-/etc/wwps/aegis/aegis}"
SERVICE="wwps-aegis"
LEDGER="/etc/wwps/aegis/firewall_owned.json"

TEST_PORT=24444
RANGE_START=24000
RANGE_END=24009
RANGE_SPEC="${RANGE_START}-${RANGE_END}/udp"

DO_INJECTION=0
NO_RESTART=0

PASS=0
FAIL=0
SKIP=0

TMPDIR="$(mktemp -d)"
BACKUP="/tmp/firewall_owned.json.bak.$$"
HAD_LEDGER=0
BACKUP_READY=0
TEST_PORTS_ADDED=0

pass() { PASS=$((PASS + 1)); printf 'PASS  %s\n' "$*"; }
fail() { FAIL=$((FAIL + 1)); printf 'FAIL  %s\n' "$*"; }
skip() { SKIP=$((SKIP + 1)); printf 'SKIP  %s\n' "$*"; }
info() { printf '      %s\n' "$*"; }

usage() {
    cat <<'EOF'
部署后自动验收：服务健康 + aegis CLI 输出可解析，可选防火墙账本故障注入。
以 root 在服务器上运行；替代人工在 TG 里点按钮逐项确认。

用法:
  sudo bash scripts/server-acceptance.sh                # 只跑 smoke，不动服务/防火墙
  sudo bash scripts/server-acceptance.sh --injection    # 追加 6 项账本故障注入
  sudo bash scripts/server-acceptance.sh --injection --no-restart
  sudo bash scripts/server-acceptance.sh --service wwps-aegis

  AEGIS_BIN=/path/to/aegis 覆盖二进制路径（默认 /etc/wwps/aegis/aegis）

风险（仅 --injection）:
  - 会重启 wwps-aegis（默认；--no-restart 可跳过，但只适用于已知刚重启过的场景）
  - 会临时删除/改写 /etc/wwps/aegis/firewall_owned.json，并增删 24444 与
    24000-24009/udp 防火墙端口；退出时 trap 恢复账本并移除这些测试端口
  - 需要 firewalld 正在运行；不满足时 injection 整体 SKIP，不算失败

退出码: 0 = 全部通过/跳过；1 = 存在 FAIL。
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --injection) DO_INJECTION=1 ;;
        --no-restart) NO_RESTART=1 ;;
        --service)
            shift
            [ $# -gt 0 ] || { echo "--service 需要参数" >&2; exit 2; }
            SERVICE="$1"
            ;;
        -h|--help) usage; exit 0 ;;
        *) echo "未知参数: $1（--help 查看用法）" >&2; exit 2 ;;
    esac
    shift
done

# 恢复失败时保留备份，宁可留下 .bak 也不能丢账本。
restore_ledger() {
    if [ "$HAD_LEDGER" = 1 ]; then
        [ -f "$BACKUP" ] || return 1
        mkdir -p "$(dirname "$LEDGER")" || return 1
        cp -a "$BACKUP" "$LEDGER" || return 1
    else
        rm -f "$LEDGER"
    fi
    rm -f "$BACKUP"
    return 0
}

cleanup() {
    if [ "$TEST_PORTS_ADDED" = 1 ]; then
        command -v firewall-cmd >/dev/null 2>&1 && {
            for spec in "${TEST_PORT}/tcp" "${TEST_PORT}/udp" "$RANGE_SPEC"; do
                firewall-cmd --permanent --remove-port="$spec" >/dev/null 2>&1 || true
                firewall-cmd --remove-port="$spec" >/dev/null 2>&1 || true
            done
            firewall-cmd --reload >/dev/null 2>&1 || true
        }
    fi

    if [ "$BACKUP_READY" = 1 ]; then
        restore_ledger || echo "WARN  账本恢复失败，备份保留在 $BACKUP" >&2
    fi

    rm -rf "$TMPDIR"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

JSON_PARSER=""
if command -v jq >/dev/null 2>&1; then
    JSON_PARSER="jq"
elif command -v python3 >/dev/null 2>&1; then
    JSON_PARSER="python3"
fi

json_valid() {
    case "$JSON_PARSER" in
        jq) jq -e . >/dev/null 2>&1 ;;
        python3) python3 -c 'import json,sys; json.load(sys.stdin)' >/dev/null 2>&1 ;;
        *) return 1 ;;
    esac
}

print_checks() {
    case "$JSON_PARSER" in
        jq) jq -c '.checks // .' 2>/dev/null || cat ;;
        python3) python3 -c 'import json,sys; d=json.load(sys.stdin); print(json.dumps(d.get("checks", d), ensure_ascii=False))' 2>/dev/null || cat ;;
        *) cat ;;
    esac
}

ledger_is_empty() {
    case "$JSON_PARSER" in
        jq) jq -e 'type == "array" and length == 0' "$LEDGER" >/dev/null 2>&1 ;;
        python3) python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); sys.exit(0 if isinstance(d,list) and not d else 1)' "$LEDGER" ;;
        *) return 1 ;;
    esac
}

list_ports() { firewall-cmd --list-ports 2>/dev/null; }

snapshot_ports() { list_ports | tr ' ' '\n' | sed '/^$/d' | sort > "$1"; }

has_port() { list_ports | tr ' ' '\n' | grep -qx "$1"; }

do_restart() {
    if [ "$NO_RESTART" = 1 ]; then
        info "--no-restart：跳过 systemctl restart $SERVICE"
        return 0
    fi
    if ! systemctl restart "$SERVICE"; then
        info "systemctl restart $SERVICE 失败"
        return 1
    fi
    local i
    for i in $(seq 1 30); do
        systemctl is-active --quiet "$SERVICE" && break
        sleep 1
    done
    if ! systemctl is-active --quiet "$SERVICE"; then
        info "$SERVICE 重启后 30 秒内未 active"
        return 1
    fi
    # 等启动时的防火墙同步跑完，避免读到中间态
    sleep 3
    return 0
}

run_smoke() {
    echo "== smoke =="

    if [ -x "$AEGIS_BIN" ]; then
        pass "二进制存在且可执行: $AEGIS_BIN"
    else
        fail "二进制不存在或不可执行: $AEGIS_BIN"
        skip "status/doctor：二进制不可用，跳过"
        return
    fi

    if systemctl is-active --quiet "$SERVICE"; then
        pass "服务 active: $SERVICE"
    else
        fail "服务非 active: $SERVICE"
    fi

    if [ -z "$JSON_PARSER" ]; then
        fail "缺少 JSON 解析器（需要 jq 或 python3）"
        return
    fi

    local out rc
    out="$("$AEGIS_BIN" --status --json 2>&1)"
    rc=$?
    if [ "$rc" -eq 0 ] && printf '%s' "$out" | json_valid; then
        pass "--status --json 可解析（$JSON_PARSER）"
    else
        fail "--status --json 失败或无法解析（exit=$rc）"
        printf '%s\n' "$out" | head -20 | sed 's/^/      /'
    fi

    out="$("$AEGIS_BIN" --doctor --json 2>&1)"
    rc=$?
    if [ "$rc" -eq 0 ] && printf '%s' "$out" | json_valid; then
        pass "--doctor --json exit=0 且可解析"
    else
        fail "--doctor --json exit=$rc（期望 0）"
        info "checks:"
        printf '%s' "$out" | print_checks | head -40 | sed 's/^/      /'
    fi
}

add_test_ports() {
    local spec
    for spec in "${TEST_PORT}/tcp" "${TEST_PORT}/udp" "$RANGE_SPEC"; do
        firewall-cmd --permanent --add-port="$spec" >/dev/null 2>&1 || true
        firewall-cmd --add-port="$spec" >/dev/null 2>&1 || true
    done
    firewall-cmd --reload >/dev/null 2>&1 || true
    TEST_PORTS_ADDED=1
}

remove_test_ports() {
    local spec
    for spec in "${TEST_PORT}/tcp" "${TEST_PORT}/udp" "$RANGE_SPEC"; do
        firewall-cmd --permanent --remove-port="$spec" >/dev/null 2>&1 || true
        firewall-cmd --remove-port="$spec" >/dev/null 2>&1 || true
    done
    firewall-cmd --reload >/dev/null 2>&1 || true
    TEST_PORTS_ADDED=0
}

run_injection() {
    echo "== injection（防火墙账本故障注入）=="

    if ! command -v firewall-cmd >/dev/null 2>&1; then
        skip "firewall-cmd 不存在，injection 全部跳过"
        return
    fi
    if ! systemctl is-active --quiet firewalld; then
        skip "firewalld 未运行，injection 全部跳过"
        return
    fi
    if [ ! -x "$AEGIS_BIN" ]; then
        skip "二进制不可执行，injection 全部跳过"
        return
    fi
    if [ "$NO_RESTART" = 1 ]; then
        info "注意：--no-restart 下账本变更不会生效，断言可能无意义"
    fi

    if [ -f "$LEDGER" ]; then
        HAD_LEDGER=1
        if ! cp -a "$LEDGER" "$BACKUP"; then
            fail "备份账本失败: $LEDGER -> $BACKUP"
            return
        fi
    fi
    BACKUP_READY=1
    info "账本已备份到 $BACKUP（退出时恢复）"

    # 2. 删除账本 + restart：不得删除任何现有端口
    snapshot_ports "$TMPDIR/ports.before"
    rm -f "$LEDGER"
    if ! do_restart; then
        fail "删除账本后重启失败"
        return
    fi
    snapshot_ports "$TMPDIR/ports.after"
    if diff -u "$TMPDIR/ports.before" "$TMPDIR/ports.after" > "$TMPDIR/ports.diff"; then
        pass "删除账本 + restart：端口列表不变"
    else
        fail "删除账本 + restart：端口列表发生变化"
        head -20 "$TMPDIR/ports.diff" | sed 's/^/      /'
    fi

    add_test_ports
    if has_port "${TEST_PORT}/tcp" && has_port "${TEST_PORT}/udp" && has_port "$RANGE_SPEC"; then
        pass "测试端口已添加: ${TEST_PORT}/tcp ${TEST_PORT}/udp $RANGE_SPEC"
    else
        fail "测试端口添加失败，后续账本检查跳过"
        return
    fi

    # 3. 损坏 JSON + restart：读账本失败必须放弃清理
    printf '{not valid json' > "$LEDGER"
    if ! do_restart; then
        fail "损坏账本后重启失败"
        return
    fi
    if has_port "${TEST_PORT}/tcp" && has_port "${TEST_PORT}/udp"; then
        pass "损坏账本 + restart：测试端口未被清理"
    else
        fail "损坏账本 + restart：测试端口被错误清理"
    fi

    # 4. 空账本 [] + restart：未记账的端口不清理
    printf '[]' > "$LEDGER"
    if ! do_restart; then
        fail "空账本后重启失败"
        return
    fi
    if has_port "${TEST_PORT}/tcp" && has_port "${TEST_PORT}/udp"; then
        pass "空账本 + restart：测试端口仍在（未记账不清理）"
    else
        fail "空账本 + restart：测试端口被错误清理"
    fi

    # 5. 单端口记账 + restart：24444 tcp/udp 被清理，账本变 []
    printf '[{"start":%d,"end":%d}]' "$TEST_PORT" "$TEST_PORT" > "$LEDGER"
    if ! do_restart; then
        fail "单端口账本后重启失败"
        return
    fi
    if ! has_port "${TEST_PORT}/tcp" && ! has_port "${TEST_PORT}/udp"; then
        pass "单端口账本 + restart：${TEST_PORT} tcp/udp 已清理"
    else
        fail "单端口账本 + restart：${TEST_PORT} 仍存在"
    fi
    if ledger_is_empty; then
        pass "单端口账本 + restart：账本已变为 []"
    else
        fail "单端口账本 + restart：账本未清空"
    fi

    # 6. 范围记账 + restart：24000-24009/udp 被清理
    printf '[{"start":%d,"end":%d}]' "$RANGE_START" "$RANGE_END" > "$LEDGER"
    if ! do_restart; then
        fail "范围账本后重启失败"
        return
    fi
    if ! has_port "$RANGE_SPEC"; then
        pass "范围账本 + restart：$RANGE_SPEC 已清理"
    else
        fail "范围账本 + restart：$RANGE_SPEC 仍存在"
    fi

    # 7. 清理测试端口并恢复账本（trap 兜底）
    remove_test_ports
    if restore_ledger; then
        BACKUP_READY=0
        pass "测试端口已清理，账本已恢复"
    else
        fail "账本恢复失败，备份保留在 $BACKUP"
    fi

    local leftover=0
    for spec in "${TEST_PORT}/tcp" "${TEST_PORT}/udp" "$RANGE_SPEC"; do
        has_port "$spec" && leftover=1
    done
    if [ "$leftover" = 1 ]; then
        fail "测试端口仍残留（trap 会在退出时再尝试）"
    fi
}

echo "WWPS 服务器验收: service=$SERVICE bin=$AEGIS_BIN"
run_smoke

if [ "$DO_INJECTION" = 1 ]; then
    run_injection
else
    info "未指定 --injection，跳过防火墙故障注入"
fi

echo
echo "== 汇总: PASS=$PASS FAIL=$FAIL SKIP=$SKIP =="
[ "$FAIL" -eq 0 ] || exit 1
exit 0
