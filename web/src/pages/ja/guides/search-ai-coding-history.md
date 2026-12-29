---
layout: "../../../layouts/Guide.astro"
locale: "ja"
slug: "search-ai-coding-history"
category: "search"
order: 7
published: "2026-12-29"
updated: "2026-12-29"
title: "Claude Code・Codex 履歴の全文検索とビューアー"
description: "SQLite FTS5 で Claude Code・Codex・Cursor・Gemini CLI など 20 ツールのローカル履歴を横断検索。ファイル・エラー絞り込み、ターミナル閲覧、オフライン HTML ビューアー出力に対応。"
faq:
  - question: "履歴の検索に API キーやクラウド送信は必要ですか？"
    answer: "不要です。Agent Dump はローカルのキャッシュディレクトリに SQLite FTS5 全文検索インデックスを構築し、完全にオフラインで検索します。元のセッションファイルは一切変更しません。"
  - question: "検索対象にはツール実行エラーも含まれますか？"
    answer: "はい。正規化されたタイトル、ユーザー・アシスタントのメッセージ本文、推論ブロック、ツール状態およびツールエラーを検索対象に含みます。has:error と組み合わせれば失敗したコマンド履歴もすぐに見つかります。"
  - question: "ブラウザで見やすいビューアーとして開くことはできますか？"
    answer: "はい。ターミナル上で agent-dump browse を使って閲覧できるほか、agent-dump export <URI> --format html --open を実行すれば、ツール呼び出し折りたたみ付きの単一オフライン HTML5 ページをブラウザで開けます。"
---

過去に AI と議論した設計判断やバグ修正の経緯を探したいのに、Claude Code・Codex・Cursor・Gemini CLI のどれで作業したか覚えていないときは、Agent Dump で 20 種類のローカル履歴をまとめて全文検索・閲覧できます。

```sh
npx @agent-dump/cli browse --here --days 30
```

`brew install xingkaixin/tap/agent-dump` などで導入できます（[すべてのインストール方法](/ja/#install)）。検索はローカルの SQLite FTS5 インデックスで完結し、API キーは不要です。

## すべてのローカル AI セッションを横断検索

直近 90 日間の履歴からキーワードで全文検索します：

```sh
agent-dump search 'auth timeout' --days 90
```

スペース区切りのすべての語がタイトル・本文・推論・ツールエラーのいずれかに出現するセッションが関連度順に表示されます。既定の対象期間は更新日時ベースで直近 7 日間です。正確な日付範囲や作成日時での絞り込みも可能です：

```sh
agent-dump search 'auth timeout' --since 2026-11-01 --until 2026-12-29
```

## プロジェクト・ファイル・エラー・モデルで絞り込む

現在のリポジトリに限定する `--here` や、`--query`（`-q`）の構造化フィルターを使えます：

```sh
# 現在のプロジェクト内で特定ツールだけ検索
agent-dump search 'database migration' --here --days 90 -q 'provider:claude,codex'

# 特定ファイルに触れたセッションやツールエラーを含むセッションを抽出
agent-dump list --here --days 30 -q 'file:auth.rs has:error'

# 特定モデルやサブエージェントを含む履歴を絞り込む
agent-dump list --days 30 -q 'model:claude-sonnet has:subagent'
```

検索語は `search` 引数に、範囲条件（`provider:`・`path:`・`file:`・`model:`・`role:`・`has:error`・`has:subagent`・`limit:`）は `--query` に指定します。

## ターミナル TUI とオフライン HTML ビューアーで閲覧

ターミナル上で対話的に検索・閲覧するには `browse` を開きます：

```sh
agent-dump browse --here --days 90 -q 'provider:claude,codex'
```

`Enter` で会話を開き、`/` で会話内検索、`n` / `N` で次の一致へ移動、`t` でツール呼び出しやエラー詳細を展開、`C` で出典付きコピーができます。ブラウザで見やすく確認したい場合はオフライン HTML 出力を使います：

```sh
agent-dump export 'claude://YOUR_SESSION_ID' --format html --open --output ./exports
```

外部リクエストなしの単一 HTML5 ファイルが生成され、ツール呼び出しの折りたたみ、ターン移動、ライト／ダークテーマに対応しています。

## 一致したメッセージ位置を特定して引用抜粋を出力

`--locate --json` を付けると、各一致箇所のメッセージロケーター（`REVISION:POSITION`）を取得できます：

```sh
agent-dump search 'database migration' --days 90 --locate --json
```

取得した URI とロケーターを指定して前後の文脈だけを Markdown・HTML・JSON で保存できます：

```sh
agent-dump 'codex://YOUR_SESSION_ID' --message 'REVISION:POSITION' --before 2 --after 3 --format markdown,json --output ./excerpts
```

ロケーターはセッションのリビジョンに紐づくため、元セッションが更新された場合は `search --locate` を再実行してください。続けて[AI Agent へのコンテキスト引き継ぎ](/ja/guides/handoff-context-to-ai-agent/)や[トークン・コスト集計](/ja/guides/ai-coding-token-cost-stats/)も参照してください。
