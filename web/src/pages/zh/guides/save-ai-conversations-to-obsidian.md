---
layout: "../../../layouts/Guide.astro"
locale: "zh"
slug: "save-ai-conversations-to-obsidian"
category: "export"
order: 11
published: "2026-10-03"
updated: "2026-12-29"
title: "把 AI 对话保存到 Obsidian 知识库"
description: "将 Codex、Claude Code 和 OpenCode 对话导出为带 YAML frontmatter 和可读文件名的 Obsidian Markdown 笔记，无需插件，本地只读。"
faq:
  - question: "把 AI 对话保存到 Obsidian 需要安装插件吗？"
    answer: "不需要。Agent Dump 直接把标准 Markdown 文件写进 Obsidian 知识库的任意子目录；加上 --frontmatter 会自动生成 YAML 属性（uri、provider、title、created_at、project、model），加上 --readable-names 会生成带日期前缀的可读文件名。"
  - question: "导出的文件会放在知识库里的哪个目录？"
    answer: "导出文件会在目标目录下按来源工具分目录存放，例如 AI Sessions/codex/ 和 AI Sessions/claudecode/。个人总结建议写在独立笔记中并双向链接到导出文件。"
  - question: "Cursor 对话也可以保存到 Obsidian 吗？"
    answer: "Cursor 支持 --format json、--format html 和 --format print，不支持 --format markdown。可以执行 agent-dump 'cursor://YOUR_COMPOSER_ID' > '/path/to/Vault/AI Sessions/cursor-note.md' 直接重定向保存可读文本。"
---

Agent Dump 可以将受支持的 AI 编码会话导出为普通 Markdown 文件，并支持通过 `--frontmatter` 写入 YAML 属性、通过 `--readable-names` 生成带日期前缀的可读文件名。把输出目录指向 Obsidian 知识库中的独立文件夹，就能直接打开、双链和检索，不需要额外插件。

```sh
npx @agent-dump/cli list --days 30 --query 'provider:codex,claude'
```

这是手动只读导出流程，不是持续同步。适合保存值得留存的讨论、问题排查过程或项目交接材料。

## 找到需要保留的对话

[安装 Agent Dump](/zh/#install) 后（或直接使用 `npx`），列出近期会话：

```sh
agent-dump list --days 30 --query 'provider:codex,claude'
```

从匹配项中复制 URI。如果只记得主题，可以先[搜索对话正文](/zh/guides/search-ai-coding-history/)。CLI 需要运行在保存原始会话的机器上。

## 导出到独立的知识库目录

将会话 ID 和示例知识库路径替换为真实值。加上 `--frontmatter` 和 `--readable-names` 可以生成 Obsidian 属性与 `<YYYY-MM-DD>-<slug>~<hash>.md` 文件名：

```sh
agent-dump export 'codex://YOUR_SESSION_ID' --format markdown --frontmatter --readable-names --output '/path/to/Your Vault/AI Sessions'
```

包含空格的路径需要引号。Windows 可以使用实际路径，例如 `C:\Notes\My Vault\AI Sessions`。输出目录必须可写，并且应当位于你拥有的独立目录中，不要指向编码工具的会话源目录。

`--frontmatter` 会在文首写入 `uri`、`provider`、`id`、`title`、`created_at`、`updated_at`、`project`、`model`、`message_count`（已知字段），方便 Obsidian 属性面板与 Dataview 直接索引。

导出文件按来源工具分目录存放。Codex 文件位于知识库内的 `AI Sessions/codex/`；Claude Code 使用 `claude://...` URI，对应目录为 `AI Sessions/claudecode/`。CLI 会打印准确的保存路径。

## 单独记录自己的结论

在 Obsidian 中打开导出的文件。把自己的决策、待办和解释写在另一篇项目笔记中，再链接到原始导出。这样可以区分对话记录和个人整理，避免把导出文件直接当作长期编辑的项目计划。

默认文件名下，同一会话再次导出会覆盖原文件（使用 `--readable-names` 时，标题变更会生成新文件名且不会删除旧快照）。源对话继续更新时，导出文件不会自动同步。

## 只保留必要上下文

完整对话可能很长。如果只需要一次决策及附近讨论，可以使用[消息定位和片段导出](/zh/guides/search-ai-coding-history/)。片段导出同样支持 `--frontmatter`，会在属性中保留源 URI、定位符和消息范围，便于以后核对。

跨多段对话的摘要可以使用[工作报告流程](/zh/guides/weekly-report-from-ai-sessions/)，再将报告保存到知识库。与直接导出的记录不同，报告是模型生成的摘要。

## 了解归档边界

Markdown 导出是可阅读的记录，不是原始 Agent 数据库、附件、执行环境或运行中任务的备份。不同 Provider 支持的格式不同，例如 Cursor 支持 `json`、`html` 和 `print`，不支持 `markdown`。可以通过 `agent-dump providers` 查看格式能力。

开启知识库同步或分享笔记前，应先检查导出内容。导出过程在本地完成，但保存后的文件会去哪里，取决于知识库自身的同步配置。

## 延伸阅读

- [每次跟 agent 聊完，你把最值钱的东西丢了](https://xingkaixin.me/posts/session-as-asset/) — 讨论如何将对话中的关键工程判断提炼为独立、可检索的笔记沉淀。
- [你跟 AI 的每一次编码对话，都在悄悄消失](https://xingkaixin.me/posts/codesesh-ai-coding-sessions-disappearing/) — 梳理为什么要长期留存并回顾 AI 编码对话记录。
