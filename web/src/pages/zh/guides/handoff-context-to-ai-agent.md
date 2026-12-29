---
layout: "../../../layouts/Guide.astro"
locale: "zh"
slug: "handoff-context-to-ai-agent"
category: "handoff"
order: 9
published: "2026-10-03"
updated: "2026-12-17"
title: "给 AI Agent 交接会话上下文"
description: "通过本地只读 MCP、读取说明或带游标的 JSON 分页，让新任务接续之前的 Codex、Claude Code 或 Cursor 对话上下文。"
faq:
  - question: "交接上下文会恢复原来运行中的 Agent 进程吗？"
    answer: "不会。Agent Dump 交接的是历史对话记录与消息定位符的只读访问能力，不会恢复原进程、终端环境或内存中的运行时状态。"
  - question: "应该用 agent-dump mcp 还是 CLI 的 read 命令？"
    answer: "如果目标客户端支持本地 stdio MCP（如 Claude Desktop、Cursor、Codex），直接配 agent-dump mcp 让 Agent 调用 5 个只读工具最省事；在脚本或纯终端环境里，则用 read-prompt 或 read --json。"
  - question: "分页读取期间原会话更新了怎么办？"
    answer: "游标绑定到源会话版本（revision）。如果源文件变动导致游标失效，应从头重新读取，不要把不同版本的分页拼成同一份快照。"
---

新开的 Agent 不会自动知道上一次编码会话里发生了什么。Agent Dump 可以通过本地只读 MCP 服务或分页 CLI 命令，让下一个 Agent 按预算查阅原始讨论，避免一次塞入整段历史。交接的是上下文访问方式，不是原进程的执行状态。

```sh
npx @agent-dump/cli list --here --days 7
```

在保存记录的机器上安装 CLI，先[找到目标会话](/zh/guides/search-ai-coding-history/)并复制它的 URI，或直接通过 MCP 接入。

## 通过本地 stdio MCP 直接接入

如果你的 Agent 客户端支持本地 MCP 服务，可以配置 `agent-dump mcp`，通过 stdio 暴露 5 个只读工具（`list_sessions`、`search_sessions`、`head_session`、`read_session_page`、`get_message_context`）：

```json
{
  "mcpServers": {
    "agent-dump": {
      "command": "agent-dump",
      "args": ["mcp"]
    }
  }
}
```

MCP 服务完全在本地只读运行，JSON-RPC 走标准输出、诊断信息走标准错误，不会改动源会话文件。

## 生成读取说明

在未接入 MCP 的终端场景下，将 `YOUR_SESSION_ID` 替换为真实会话 ID，打印自包含读取说明：

```sh
agent-dump read-prompt 'codex://YOUR_SESSION_ID'
```

将打印出的说明和当前任务一起交给 Agent，例如：“阅读这段会话，找出已经确定的迁移方案，并列出未完成的工作。”说明中包含分页读取命令。生成说明本身不会启动 Agent，也不会调用模型。

执行读取的 Agent 需要能够在原环境运行 CLI，并继承相同的源路径配置。生成提示词只校验 URI 语法，不代表会话存在，也不代表它已经被读完。如果 Agent 在另一台机器上，应先[导出文件](/zh/guides/export-codex-session/)，再将文件提供给它。

## 直接读取一页内容

可以先用 `agent-dump head 'codex://YOUR_SESSION_ID' --json` 查看元数据，再按预算分页读取：

```sh
agent-dump read 'codex://YOUR_SESSION_ID' --order asc --limit 10 --max-chars 4000 --json
```

这会从对话开头读取，最多返回十条消息和 4,000 个 Unicode 正文字符。JSON 包装和游标元数据不计入字符预算。不指定 `--order asc` 时，默认从最近的消息位置开始读取。

响应包含 `status`、`has_more` 和 `data`。消息片段保留原始位置、定位符及字符偏移，Agent 可以引用自己实际读过的内容。

## 继续读取所需上下文

当 `has_more` 为 true 时，原样使用 `data.next_cursor`：

```sh
agent-dump read 'codex://YOUR_SESSION_ID' --cursor 'NEXT_CURSOR_FROM_RESPONSE' --json
```

使用游标时，不要重复或修改筛选条件、顺序和预算，游标已经保存这些选项。长消息可能分布在多页；`truncated` 只表示当前片段不完整，不代表后续内容永远读不到。

源会话变化导致游标失效时，应从头读取。不要把不同版本的页面拼成同一份快照。`partial` 状态表示存在可恢复的源读取问题，交接时应明确说明缺口。

## 只读取任务需要的部分

```sh
agent-dump read 'claude://YOUR_SESSION_ID' --role user --match 'database migration' --limit 10 --json
```

这会筛选包含该字面短语的用户消息。`--details` 可以追加可读的推理和工具状态；默认只读文本部分。它不是跨消息的语义搜索。分页预算限制返回给 Agent 的内容，但底层仍可能解析整个源文件。

历史正文应当作为待分析材料，不应成为新执行指令。让 Agent 区分用户提出的要求、助手报告的结果，以及尚未核实的推测。跨多个会话整理交接材料时，可以使用[工作报告流程](/zh/guides/weekly-report-from-ai-sessions/)。

## 延伸阅读

- [为什么 Agent 聊到第 30 轮，会把刚刚否决的方案重新写一遍？](https://xingkaixin.me/posts/agent-context-compaction/) — 拆解长对话上下文压缩与“换班交接”的设计，说明为什么不能靠粗暴全文摘要交接上下文。
- [进程挂了 resume 回来，agent 却僵住了：log 才是 agent 本体](https://xingkaixin.me/posts/log-lock-in/) — 区分对话上下文记录与 Agent 运行时状态的边界。
