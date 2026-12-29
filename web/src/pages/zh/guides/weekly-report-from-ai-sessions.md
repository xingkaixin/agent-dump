---
layout: "../../../layouts/Guide.astro"
locale: "zh"
slug: "weekly-report-from-ai-sessions"
category: "reports"
order: 10
published: "2026-10-03"
updated: "2026-12-17"
title: "从 AI 编码会话生成日报或周报"
description: "将保存的 AI 编码对话整理成工作报告。先用 --dry-run 确认范围，再选择预切分输入包（--emit-bundle）、提示词交接或内置 AI 汇总。"
faq:
  - question: "生成周报一定要配置 AI API Key 吗？"
    answer: "不需要。使用 collect --emit-bundle（推荐）或 --emit-prompt 可以在不配置任何 API Key 的情况下准备输入材料，直接交给现有的编码 Agent 汇总；只有使用内置 AI 汇总时才需要配置模型服务。"
  - question: "跨越多天的长会话会如何统计到本周？"
    answer: "collect 按每段可见用户/助手文本的实际本地日期筛选。旧会话中发生在本周期内的内容会被纳入，周期之外以及缺少可靠时间戳的文本会被排除。"
  - question: "pm 模式和 insight 模式有什么区别？"
    answer: "默认 pm 模式按日期和工作目录合并进度，适合汇报；--collect-mode insight 保留单会话归属，重点整理目标、卡点和方案转折。"
---

Agent Dump 可以把已保存的编码对话整理成工作报告，归纳用户要做什么、关键决策，以及 Agent 明确报告的结果。它适合准备日报或周报，但不会独立验证改动是否真的发布，分享前仍应核对重要结论。

```sh
npx @agent-dump/cli collect --days 7 --here --dry-run
```

先[安装 CLI](/zh/#install)（或直接用 `npx`），确认目标会话保存在当前机器上。

## 先预览报告范围

使用明确日期，便于重复核对。下面日期只是示例，请替换为实际报告周期：

```sh
agent-dump collect --since 2026-09-28 --until 2026-10-02 --query 'provider:codex,claude path:.' --dry-run
```

从项目工作目录中运行。日期包含首尾两天，按可见文本段的实际本地日期筛选。跨数天的长会话会拆成每日单元，旧会话中发生在本周的内容也会纳入，本周之外的文本不算作本期工作。没有可靠时间的文本直接排除，不借用会话日期。需要跨项目报告时，移除 `path:.`。

在请求汇总前检查候选来源和诊断。缺失或读失败的会话是覆盖缺口，不能当作没有工作发生。

## 交给现有 Agent 处理（无需 API Key）

推荐用 `--emit-bundle` 生成确定性的预切分输入包（包含 `INSTRUCTIONS.md`、`manifest.json` 和带 `<uri>#msg-<N>` 定位符的 `units/`），让外部 Agent 直接读取而无需自己写分页脚本：

```sh
agent-dump collect --since 2026-09-28 --until 2026-10-02 --query 'provider:codex,claude path:.' --emit-bundle --output ./bundle --save ./reports/weekly.md --json
```

把 `./bundle/INSTRUCTIONS.md` 交给现有编码 Agent，让它据此写出 `./reports/weekly.md`。

如果更习惯单文件提示词交接，也可以用 `--emit-prompt` 写出提示词，并先用 `--verify-manifest` 校验清单：

```sh
agent-dump collect --emit-prompt --since 2026-09-28 --until 2026-10-02 --query 'provider:codex,claude path:.' --output ./prompt.txt --save ./reports/weekly.md
agent-dump collect --verify-manifest ./prompt.txt --json
```

`--save` 只用来指明最终报告的目标路径；`--emit-bundle` 和 `--emit-prompt` 本身都不会调用模型或生成最终报告。

## 使用配置好的 AI 服务汇总

通过 `agent-dump config edit` 配置 `[ai]`，具体字段见[配置参考](https://github.com/xingkaixin/agent-dump/blob/main/README_zh.md)。然后执行：

```sh
agent-dump collect --since 2026-09-28 --until 2026-10-02 --query 'provider:codex,claude path:.' --save ./reports/weekly.md
```

与本地搜索和导出不同，内置 AI collect 会将选中的对话内容发送给配置的模型服务。先确认来源范围，再选择适合当前项目的服务。

Collect 分块处理符合条件的 user/assistant 可见文本，排除 system/developer 消息、工具结果、推理和计划。没有有效可见文本的会话会被忽略。默认 PM 报告按日期和已知工作目录汇总；`--collect-mode insight` 改为整理想做什么、卡在哪、转折点。内置报告指令目前生成中文报告。

## 核对最终结果

打开 `./reports/weekly.md`，检查日期范围、来源归属、遗漏会话和不完整标记。完整覆盖输入不意味着摘要保留了每个细节。重要结论可以通过[搜索和消息上下文](/zh/guides/search-ai-coding-history/)回到原始对话核对。

如果需要长期保存项目材料，可以继续阅读[将对话保存到 Obsidian](/zh/guides/save-ai-conversations-to-obsidian/)。
