---
layout: "../../../layouts/Guide.astro"
locale: "ja"
slug: "export-claude-code-conversations"
category: "export"
order: 2
published: "2026-11-24"
updated: "2026-12-29"
title: "Claude Code セッションを Markdown・HTML・JSON にエクスポート"
description: "ローカルの Claude Code セッションや会話履歴を Markdown・オフライン HTML・構造化 JSON（トークン統計付き）で保存。一括エクスポートや見つからない時の確認方法も解説。"
faq:
  - question: "Claude Code のローカルセッションはどこに保存されていますか？"
    answer: "Claude Code は ~/.claude/projects/<project>/<session>.jsonl に会話ログを保存し、サブエージェントの履歴は <session>/subagents/ 配下にあります。カスタムディレクトリを使う場合は CLAUDE_CONFIG_DIR を設定してください。"
  - question: "Agent Dump の --format json と Claude Code の --output-format json は何が違いますか？"
    answer: "Claude Code の --output-format json は単回実行の結果オブジェクトを標準出力に出します。Agent Dump の --format json は ~/.claude/projects の JSONL をオフラインで読み取り、正規化メッセージと total_input_tokens / total_output_tokens を出力します（ローカル JSONL には USD コストが記録されないため stats.total_cost は 0 になります）。"
  - question: "claude.ai Web 版の会話もエクスポートできますか？"
    answer: "いいえ。Agent Dump はローカルに保存された Claude Code CLI のセッションのみを読み取ります。claude.ai Web アカウントや conversations.json のアーカイブには対応していません。"
---

Agent Dump を使うと、ローカルに保存された Claude Code CLI のセッションを Markdown や構造化 JSON ファイルとして書き出せます。Markdown はプロジェクトメモやレビュー記録に、JSON はスクリプト処理や集計に向いています。元の Claude Code セッション記録は変更されません（本ガイドはローカルの Claude Code CLI セッションを対象としており、claude.ai Web 版のデータエクスポートとは異なります）。

```sh
npx @agent-dump/cli list --days 30 --query 'provider:claude'
```

## インストールしてセッションを探す

Claude Code を実行したマシン上で操作します。Homebrew やシェルインストーラーで導入するか、`npx` でそのまま実行できます：

```sh
# macOS / Linux (Homebrew)
brew install xingkaixin/tap/agent-dump

# またはインストールせずにすぐ試す (Node.js 22+)
npx @agent-dump/cli list --days 30 --query 'provider:claude'
```

[シェルインストーラー、Scoop、uv、npm など他のインストール方法](/ja/#install)も利用できます。一覧表示は直近 30 日以内に更新されたセッションを抽出するため、作成が古くても最近再開した対話が含まれます。作成日時で絞り込む場合は `--time-field created` を追加してください。

タイトルと作業ディレクトリから対象の対話を確認し、完全な `claude://...` URI をコピーします。現在のプロジェクトだけに絞る場合は、プロジェクトディレクトリで実行します：

```sh
agent-dump list --days 30 --query 'provider:claude path:.'
```

## 読みやすい Markdown としてエクスポート

`YOUR_SESSION_ID` を一覧の実際のセッション ID に置き換えて実行します：

```sh
agent-dump export 'claude://YOUR_SESSION_ID' --format markdown --output ./exports
```

実行後に保存パスが表示されます。Markdown ファイルは現在の作業ディレクトリ配下の `./exports/claudecode/` に書き出されます。表示されたファイルをエディタで開けば内容を確認できます。これは持ち運び可能な対話記録であり、元の Agent プロセスや実行状態を再開するものではありません。

## 構造化 JSON も同時に残す

人間が読むメモと、スクリプト処理用の構造化データを一度に書き出せます：

```sh
agent-dump export 'claude://YOUR_SESSION_ID' --format json,markdown --output ./exports
```

`--format json` は正規化された JSON ファイルを書き出します。セッションメタデータ（`id`、`title`、`directory`、`version`、`time_created`、`time_updated`）、集計 `stats`（`total_input_tokens`、`total_output_tokens`、`total_cost`、`message_count`）、および `messages` 配列（`role`、`model`、`time_created`、`tokens`、`cost`、構造化 `parts`）が含まれます。未加工の元ファイルが必要な場合は `--format raw` で `.raw.jsonl` をそのままコピーできます。

`--format json` はファイルへのエクスポートであり、検索や読み取りモードで標準出力へ構造化 JSON を出す `--json` とは別です。ブラウザで見やすく確認したい場合は `agent-dump export 'claude://YOUR_SESSION_ID' --format html --open --output ./exports` でオフライン HTML5 ページを開けます。長い会話の一部だけをスクリプトで取得したい場合は、[AI Agent へのコンテキスト引き継ぎ](/ja/guides/handoff-context-to-ai-agent/)を使ってページ単位で読み取ってください。

## 複数セッションをまとめてエクスポート

ターミナル上で対話的にプレビューして複数セッションをまとめてエクスポートする場合：

```sh
agent-dump browse --days 30 --query 'provider:claude'
```

`Space` で複数セッションを選択し、`e` でまとめてエクスポートできます。形式と出力先を先に指定して選択画面を開く場合は `agent-dump export --query 'provider:claude' --format markdown --output ./exports` を実行してください。

## 履歴が見つからない場合

`agent-dump providers` でデータソースが認識されているか確認し、古い対話なら `--days` を広げてください。Claude Code を実行したのと同じ OS アカウント・同じマシンで操作しているかも確認します。`path:.` は記録された作業ディレクトリと一致するセッションだけを返すため、除外されていないか外して試してください。

Agent Dump はローカル保存済みの履歴のみを読み取ります。リモートアカウントから取得したり、削除された元ファイルを復元したりはできません。エクスポートしたファイルを共有する前に、公開すべきでないプロジェクト情報が含まれていないか確認してください。

続けて [履歴の全文検索とビューアー](/ja/guides/search-ai-coding-history/)、[トークン・コスト集計](/ja/guides/ai-coding-token-cost-stats/)、または [Save AI conversations to Obsidian（英語）](/guides/save-ai-conversations-to-obsidian/) も活用できます。
