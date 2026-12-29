---
layout: "../../../layouts/Guide.astro"
locale: "ja"
slug: "handoff-context-to-ai-agent"
category: "handoff"
order: 9
published: "2026-12-29"
updated: "2026-12-29"
title: "AI Agent に過去の会話コンテキストを引き継ぐ（MCP 対応）"
description: "ローカル読み取り専用 MCP サーバー（agent-dump mcp）、読み取りプロンプト、カーソル付き JSON ページングで、Codex・Claude Code・Cursor の過去履歴を次の AI Agent へ安全に引き継ぐ手順。"
faq:
  - question: "コンテキストの引き継ぎで実行中の Agent プロセスも復元されますか？"
    answer: "いいえ。Agent Dump が引き継ぐのは過去の会話ログとメッセージ位置情報への読み取り専用アクセスです。ライブプロセスやシェル環境、メモリ上のツール状態は復元しません。"
  - question: "agent-dump mcp と CLI の read コマンドはどう使い分けますか？"
    answer: "Claude Desktop・Cursor・Codex などローカル stdio MCP に対応したクライアントでは agent-dump mcp を設定するのが最も簡単です（5 つの読み取り専用ツールを公開）。シェルスクリプトや MCP 非対応環境では read-prompt や read --json を使ってください。"
  - question: "ページング読み取りの途中で元のセッションが更新された場合は？"
    answer: "カーソルは元セッションのリビジョンに紐づきます。元ファイルが更新されてカーソルが無効になった場合は、異なるリビジョンのページを混ぜず最初から読み直してください。"
---

新しく立ち上げた AI Agent は、以前のコーディングセッションで決まった方針や失敗した試行を知りません。Agent Dump を使えば、会話全体をそのままプロンプトに貼るのではなく、ローカル読み取り専用 MCP サーバーやページング CLI を通じて必要な文脈だけを安全に引き継げます。

```sh
npx @agent-dump/cli list --here --days 7
```

履歴が保存されているマシンに CLI を導入し、[履歴検索](/ja/guides/search-ai-coding-history/)で対象セッションの URI を確認するか、MCP で直接接続してください。

## ローカル stdio MCP サーバーで直接接続

MCP 対応の Agent クライアントであれば、`agent-dump mcp` を登録するだけで 5 つの読み取り専用ツール（`list_sessions`・`search_sessions`・`head_session`・`read_session_page`・`get_message_context`）を stdio 経由で公開できます：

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

MCP サーバーはローカル読み取り専用で動作し、標準出力に JSON-RPC、標準エラーに診断ログを出力します。元のセッションファイルは変更しません。

## 読み取り手順プロンプトを生成

MCP を使わないターミナル環境では、`YOUR_SESSION_ID` を実際の ID に置き換えて自己完結型の読み取り指示を出力します：

```sh
agent-dump read-prompt 'codex://YOUR_SESSION_ID'
```

出力された指示に実際のタスク（例：「このセッションを読み、合意した移行方針と未完了項目を整理して」）を添えて次の Agent に渡します。`read-prompt` 自体は別 Agent の起動やモデル呼び出しを行いません。別マシンの Agent に渡す場合は、先に[セッションをファイルへエクスポート](/ja/guides/export-codex-session/)してください。

## 文字数予算を指定して JSON ページを直接読む

まず `agent-dump head 'codex://YOUR_SESSION_ID' --json` でメタデータを確認し、必要に応じてページ単位で読み込みます：

```sh
agent-dump read 'codex://YOUR_SESSION_ID' --order asc --limit 10 --max-chars 4000 --json
```

会話の先頭から最大 10 メッセージ・本文 4,000 Unicode 文字までを返します。レスポンスの `has_more` が `true` の間は、`data.next_cursor` を変更せずにそのまま渡して続きを読みます：

```sh
agent-dump read 'codex://YOUR_SESSION_ID' --cursor 'NEXT_CURSOR_FROM_RESPONSE' --json
```

カーソル指定時はフィルター・並び順・予算オプションを繰り返したり変更したりしないでください。

## タスクに必要な発言だけを読み込む

```sh
agent-dump read 'claude://YOUR_SESSION_ID' --role user --match 'database migration' --limit 10 --json
```

特定のフレーズを含むユーザー発言だけを抽出できます。`--details` を追加すると推論テキストやツール状態も含められます。履歴本文は新しい実行命令ではなく参考資料として扱い、要件・報告結果・未検証の推測を区別して引き継いでください。

複数セッションにまたがる使用量分析は[トークン・コスト集計](/ja/guides/ai-coding-token-cost-stats/)、レポート作成は [Weekly Work Reports（英語）](/guides/weekly-report-from-ai-sessions/) を参照してください。
