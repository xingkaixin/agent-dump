---
layout: "../../../layouts/Guide.astro"
locale: "zh"
slug: "ai-coding-token-cost-stats"
category: "reports"
order: 8
published: "2026-12-29"
updated: "2026-12-29"
title: "统计 Claude Code、Codex 与 Cursor 的 Token 和费用"
description: "用 agent-dump stats 离线统计 Claude Code、Codex、Cursor、OpenCode 等 20 款 AI 编码工具的 Token 消耗、缓存读取与已记录费用，支持按模型、日期或项目分组与 JSON 导出。"
faq:
  - question: "如果某个工具没有记录费用，agent-dump stats 会按单价估算吗？"
    answer: "不会。Agent Dump 只汇总源会话文件中实际记录的美元费用（recorded_cost_usd）。未记录费用的会话会计入 unpriced_sessions，且 recorded_cost_usd 为 null，不会用估算值或 0 伪装成免费。"
  - question: "为什么本地 Claude Code 会话的 recorded_cost_usd 是 null？"
    answer: "Claude Code 无头模式的 --output-format json 会在标准输出打印 total_cost_usd，但磁盘上的 ~/.claude/projects/*.jsonl 只记录输入、输出与缓存 Token，不保存美元账单。Agent Dump 会精确汇总全部 Token，并将未计费会话明确标记在 unpriced_sessions 中。"
  - question: "每次运行 stats 都会全量重扫几千个历史会话吗？"
    answer: "不会。Agent Dump 内置基于文件指纹的本地增量 SQLite 用量缓存，重复查询速度很快，且始终对源会话文件保持严格只读。"
---

使用 `agent-dump stats` 可以在本地离线汇总 Codex、Claude Code、Cursor、OpenCode、Cherry Studio、Gemini CLI 等 20 款 AI 编码工具的会话数、输入/输出/缓存 Token 以及已记录的美元费用。整个过程完全只读，无需配置任何 API Key。

```sh
npx @agent-dump/cli stats --days 30 --group-by model
```

运行上方命令即可免安装按模型统计近 30 天的本地用量，或通过 `brew install xingkaixin/tap/agent-dump` 安装原生二进制（[全部安装选项](/zh/#install)）。

## 按工具、模型、日期或会话分组统计

`--group-by` 支持 `provider`（默认）、`model`、`day`、`week`、`month` 和 `session` 六种维度：

```sh
# 按 AI 编码工具对比近 30 天用量
agent-dump stats --days 30 --group-by provider

# 按模型统计 Token 分布
agent-dump stats --days 30 --group-by model

# 按天或按周复盘精确时间段内的消耗
agent-dump stats --since 2026-12-01 --until 2026-12-31 --group-by day
agent-dump stats --days 90 --group-by week

# 找出消耗最高的单个会话
agent-dump stats --days 30 --group-by session
```

`stats` 始终按会话创建时间开窗（不接受 `--time-field`）；需要固定口径的月度核对时，显式传入 `--since` 与 `--until` 即可覆盖 `--days`。

## 限定当前项目或指定工具范围

在任意代码仓库根目录加上 `--here`，即可只统计当前项目的会话，也可以通过 `--query`（`-q`）组合结构化条件：

```sh
# 只统计当前仓库的 Token 消耗
agent-dump stats --here --days 30 --group-by model

# 对比 Codex 与 Claude Code 的全局用量
agent-dump stats --days 30 -q 'provider:codex,claude' --group-by provider

# 只看使用特定模型或出现工具报错的会话
agent-dump stats --days 30 -q 'model:claude-sonnet has:error' --group-by session
```

指定 `provider:` 时会在发现阶段直接剪枝，不会扫描未选中的工具目录。

## 输出结构化 JSON 供脚本或报表使用

加上 `--json` 输出稳定的 `schema_version: 1` JSON 结构，可直接接入 `jq`、DuckDB 或电子表格：

```sh
agent-dump stats --since 2026-12-01 --until 2026-12-31 --group-by model --json
```

返回的 `data` 包含 `total`、`by_provider`、`by_time`、`group_by` 和 `groups`：

```json
{
  "schema_version": 1,
  "kind": "stats",
  "status": "ok",
  "data": {
    "total": {
      "sessions": 42,
      "known_messages": 618,
      "unknown_message_count_sessions": 0,
      "input_tokens": 1842100,
      "output_tokens": 219450,
      "cache_read_tokens": 1240500,
      "cache_write_tokens": 98200,
      "total_tokens": 2061550,
      "recorded_cost_usd": 4.82,
      "priced_sessions": 11,
      "unpriced_sessions": 31
    },
    "group_by": "model",
    "groups": [
      {
        "key": "claude-sonnet-4-5",
        "label": "claude-sonnet-4-5",
        "sessions": 18,
        "known_messages": 284,
        "unknown_message_count_sessions": 0,
        "input_tokens": 920400,
        "output_tokens": 112300,
        "cache_read_tokens": 680200,
        "cache_write_tokens": 54100,
        "total_tokens": 1032700,
        "recorded_cost_usd": null,
        "priced_sessions": 0,
        "unpriced_sessions": 18
      }
    ]
  }
}
```

## 区分“已记录费用”与“未计费会话”

不同 AI 编码工具保存在本地的计费字段不同：

- **记录了 USD 费用的工具**（如 OpenCode、Cherry Studio 的美元条目）会汇总到 `recorded_cost_usd`，并计入 `priced_sessions`。
- **只记录 Token 的工具**（如 Claude Code CLI 的本地 `~/.claude/projects/*.jsonl`、Codex、Cursor 等）会精确统计 `input_tokens`、`output_tokens`、`cache_read_tokens`、`cache_write_tokens` 与 `total_tokens`，而 `recorded_cost_usd` 保持 `null` 并计入 `unpriced_sessions`。

Agent Dump 不会在缺少原始账单时套用猜测价格表。如果需要查看单段 Claude Code 会话逐轮的 Token 明细，可看[将 Claude Code 对话导出为 JSON](/zh/guides/export-claude-code-conversations/)。

## 从统计结果钻取到具体会话

当 `--group-by session` 定位到高消耗会话时，可以直接导出离线 HTML 在浏览器展开排查，或在终端阅读器里检索：

```sh
# 导出无网络依赖的离线 HTML5 页面并在浏览器打开
agent-dump export 'claude://YOUR_SESSION_ID' --format html --open --output ./exports

# 或在终端阅读器中按当前项目浏览
agent-dump browse --here --days 30
```

接下来可以[跨工具搜索与浏览 AI 编码历史](/zh/guides/search-ai-coding-history/)，或[从 AI 会话生成日报与周报](/zh/guides/weekly-report-from-ai-sessions/)。
