#!/usr/bin/env bash
# 在 Ubuntu CI 的独立终端里填写两次向导，不启动服务或调用 Codex。
set -euo pipefail

project=$(realpath -- "$(dirname -- "$0")/..")
test -x "$project/target/debug/fundeploy"
work=$(mktemp -d)
config_dir="$work/.farfarfun/funfleet"
repo="$work/git workspace"
owner=wizard-test-owner-0123456789abcdef
trap 'tmux -S "$work/tmux.sock" kill-server 2>/dev/null || true; rm -rf -- "$work"' EXIT

wizard_tmux() { tmux -u -S "$work/tmux.sock" -f /dev/null "$@"; }

start_wizard() {
    role=$1
    # 清空 CI、NONINTERACTIVE 和宿主机凭据。成功退出后保留终端，便于检查最终输出。
    wizard_tmux new-session -d -s "$role" -c "$project" -x 160 -y 36 \
        env -i HOME="$work" PATH=/usr/bin:/bin LANG=C.UTF-8 TERM=xterm-256color \
        bash -ec 'target/debug/fundeploy service funfleet config; echo wizard-complete; exec sleep 60'
}

wait_for_prompt() {
    local attempt screen
    for ((attempt = 0; attempt < 100; attempt++)); do
        screen=$(wizard_tmux capture-pane -p -S - -t "$role")
        if [[ $screen == *"$owner"* || $screen == *"${runner_token:-$owner}"* ]]; then
            echo "向导回显了令牌" >&2
            exit 1
        fi
        [[ $screen == *"$1"* ]] && return 0
        sleep 0.1
    done
    printf '%s 向导未出现预期提示 %s\n' "$role" "$1" >&2
    exit 1
}

answer_prompt() {
    wait_for_prompt "$1"
    wizard_tmux send-keys -t "$role" "${@:2}" Enter
}

start_wizard hub
answer_prompt '选择 FunFleet 角色'
answer_prompt '本机监听端口'
answer_prompt '建议 Runner 使用的 Hub 根地址'
answer_prompt '启用需单次授权的隔离写入'
answer_prompt '保留所有机器'
wait_for_prompt '所有者令牌（回车'
wizard_tmux send-keys -t "$role" -l "$owner"
answer_prompt "${owner//?/*}"  # 提交前检查每个字符都已被掩码替换。
wait_for_prompt wizard-complete
jq -e --arg owner "$owner" '
    .port == 8820 and .url == "http://127.0.0.1:8820" and .writes == false
    and .token == $owner and (.runners.local | length) == 64
' "$config_dir/hub.json" >/dev/null
runner_token=$(jq -r '.runners.local' "$config_dir/hub.json")

env -i HOME="$work" PATH=/usr/bin:/bin git init -q "$repo"
start_wizard runner
answer_prompt '选择 FunFleet 角色' Down
answer_prompt 'Hub 地址'
answer_prompt 'Hub 登记的机器名'
answer_prompt '授权的 Git 仓库' "$repo"
answer_prompt '并发数'
answer_prompt 'Hub 私有 CA 文件'
answer_prompt '使用只读 Codex app-server'
answer_prompt '机器令牌'
answer_prompt '使用 Runner 专用 Codex 网关'
wait_for_prompt wizard-complete
jq -es --arg root "$repo" '
    .[0] as $hub | .[1] | .hub == $hub.url and .name == "local" and .token == $hub.runners.local
    and .root == $root and .parallel == 1 and .app_server == false and .gateway == null
' "$config_dir/hub.json" "$config_dir/runner.json" >/dev/null
