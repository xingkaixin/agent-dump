---
layout: "../../../layouts/Guide.astro"
locale: "ja"
slug: "ai-coding-token-cost-stats"
category: "reports"
order: 8
published: "2026-12-29"
updated: "2026-12-29"
title: "Claude Code・Codex・Cursor のトークンとコストを集計"
description: "agent-dump stats で Claude Code・Codex・Cursor・OpenCode など 20 ツールのトークン数・キャッシュ読み取り・記録済み USD コストをローカル集計。モデル別・日別集計と JSON 出力に対応。"
faq:
  - question: "ツール側がコストを記録していない場合、推測単価で計算されますか？"
    answer: "いいえ。Agent Dump は元セッションに記録されている USD コスト（recorded_cost_usd）のみを集計します。コスト記録がないセッションは unpriced_sessions に分類され、recorded_cost_usd は null のままになります。"
  - question: "Claude Code のローカルセッションで recorded_cost_usd が null になるのはなぜですか？"
    answer: "Claude Code の --output-format json は標準出力に total_cost_usd を出しますが、ローカルの ~/.claude/projects/*.jsonl には入力・出力・キャッシュトークンのみが保存されます。Agent Dump はトークン合計を正確に集計し、価格未記録のセッションを明示します。"
  - question: "実行のたびにすべての履歴ファイルを最初から読み込み直しますか？"
    answer: "いいえ。ファイル指紋に基づく増分 SQLite キャッシュをローカルに保持するため、数千件の履歴でも高速に再集計でき、元ファイルには一切書き込みません。"
---

`agent-dump stats` を使うと、Codex・Claude Code・Cursor・OpenCode・Cherry Studio・Gemini CLI など 20 種類のローカル AI コーディングツールを横断して、セッション数・入力／出力／キャッシュトークン・記録済み USD コストをオフラインで集計できます。API キーは不要で、元ファイルは読み取り専用です。

```sh
npx @agent-dump/cli stats --days 30 --group-by model
```

上のコマンドでインストールせずに直近 30 日間のモデル別トークン使用量を確認できます。継続利用する場合は `brew install xingkaixin/tap/agent-dump` などで導入してください（[すべてのインストール方法](/ja/#install)）。

## プロバイダー・モデル・日付・セッション別に集計

`--group-by` には `provider`（既定）・`model`・`day`・`week`・`month`・`session` を指定できます：

```sh
# ツール別に直近 30 日間を比較
agent-dump stats --days 30 --group-by provider

# モデル別のトークン消費を確認
agent-dump stats --days 30 --group-by model

# 正確な期間を日別・週別で集計
agent-dump stats --since 2026-12-01 --until 2026-12-31 --group-by day
agent-dump stats --days 90 --group-by week

# 消費量が大きい個別セッションを特定
agent-dump stats --days 30 --group-by session
```

`stats` は常にセッションの作成日時で集計対象を絞り込みます（`--time-field` は対象外）。月次レポートのように再現性が必要な集計には、`--since` と `--until` を指定して `--days` を上書きします。

## 現在のリポジトリや特定ツールだけに絞り込む

リポジトリのルートで `--here` を付けると現在のプロジェクトだけを集計でき、`--query`（`-q`）で構造化フィルターも組み合わせられます：

```sh
# 現在のプロジェクトのみ集計
agent-dump stats --here --days 30 --group-by model

# Codex と Claude Code だけを比較
agent-dump stats --days 30 -q 'provider:codex,claude' --group-by provider

# 特定モデルやツールエラーが発生したセッションのみ集計
agent-dump stats --days 30 -q 'model:claude-sonnet has:error' --group-by session
```

`provider:` を指定するとスキャン前に探索対象を絞り込むため、未選択ツールのディレクトリは読み込まれません。

## スクリプト・可視化向けに構造化 JSON で出力

`--json` を付けると、`jq` や DuckDB、スプレッドシートへそのまま渡せる `schema_version: 1` の JSON を出力します：

```sh
agent-dump stats --since 2026-12-01 --until 2026-12-31 --group-by model --json
```

`data` には `total`・`by_provider`・`by_time`・`group_by`・`groups` が含まれ、各行に `input_tokens`・`output_tokens`・`cache_read_tokens`・`cache_write_tokens`・`total_tokens`・`recorded_cost_usd`・`priced_sessions`・`unpriced_sessions` が入ります。

## 記録済みコストと未記録セッションの見方

ローカルに保存される利用統計はツールごとに異なります：

- **USD コストを記録するツール**（OpenCode や Cherry Studio の USD 記録など）は `recorded_cost_usd` と `priced_sessions` に加算されます。
- **トークン数のみ記録するツール**（Claude Code CLI のローカル JSONL、Codex、Cursor など）は各種トークンを正確に集計しつつ、`recorded_cost_usd` は `null`、`unpriced_sessions` に計上されます。

単一セッションのメッセージ別トークン配列を確認したい場合は、[Claude Code セッションのエクスポート](/ja/guides/export-claude-code-conversations/)を参照してください。

## 高消費セッションの中身をそのまま確認

`--group-by session` で見つかったセッションは、オフライン HTML としてブラウザで開くかターミナルで検索できます：

```sh
# 外部通信なしの単一 HTML5 ファイルとしてブラウザで確認
agent-dump export 'claude://YOUR_SESSION_ID' --format html --open --output ./exports

# ターミナルリーダーで現在のプロジェクト履歴を閲覧
agent-dump browse --here --days 30
```

続けて[AI コーディング履歴の全文検索とビューアー](/ja/guides/search-ai-coding-history/)や[AI Agent へのコンテキスト引き継ぎ](/ja/guides/handoff-context-to-ai-agent/)も参照してください。
