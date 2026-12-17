---
layout: "../../../layouts/Guide.astro"
locale: "ja"
slug: "export-cursor-chat-history"
category: "export"
order: 3
updated: "2026-12-06"
title: "Cursor のチャット・Composer 履歴を state.vscdb からエクスポート"
description: "ローカルの Cursor globalStorage/state.vscdb を読み取り専用で開き、Composer 履歴を一覧・検索・JSON エクスポートまたはテキスト出力する方法を解説。"
faq:
  - question: "Cursor のローカルチャット履歴はどこに保存されていますか？"
    answer: "Cursor は Composer の対話履歴を globalStorage/state.vscdb に保存します。既定パスは macOS が ~/Library/Application Support/Cursor/User、Windows が %APPDATA%\\Cursor\\User、Linux が ~/.config/Cursor/User です。ワークスペースパスは workspaceStorage/*/workspace.json から解決されます。"
  - question: "Cursor の履歴は Markdown 形式で直接エクスポートできますか？"
    answer: "Cursor がサポートする形式は --format json と --format print で、--format markdown と --format raw は対象外です。ただし URI をそのまま出力すると読みやすい Markdown 形式のテキストが標準出力に出るため、agent-dump 'cursor://YOUR_COMPOSER_ID' > session.md で保存できます。"
  - question: "state.vscdb を読み取ると起動中の Cursor に影響しますか？"
    answer: "影響しません。Agent Dump は Cursor の SQLite データベースを読み取り専用モードで開き、Cursor のユーザーデータディレクトリには一切書き込みません。"
---

Cursor はローカルの Composer・チャット履歴を内部 SQLite データベース（`state.vscdb`）に保存しているため、エディタ外から検索したり記録を残したりしにくい構造です。Agent Dump はこのデータベースを読み取り専用で開き、IDE データを変更せずに一覧表示・全文検索・閲覧・JSON エクスポートを実行できます。

```sh
npx @agent-dump/cli list --days 30 --query 'provider:cursor'
```

## インストールまたはインストールせずに実行

```sh
# macOS / Linux (Homebrew)
brew install xingkaixin/tap/agent-dump

# macOS / Linux (シェルインストーラー)
curl -sSfL https://github.com/xingkaixin/agent-dump/releases/latest/download/install.sh | sh

# インストールせずにすぐ試す (Node.js 22+)
npx @agent-dump/cli list --days 30 --query 'provider:cursor'
```

Windows（Scoop）、`uv`、`npm` などその他の方法は[すべてのインストール方法](/ja/#install)を参照してください。インストールせずに `npx` で使う場合は、以降のコマンド先頭の `agent-dump` を `npx @agent-dump/cli` に置き換えて実行します。

## Cursor の Composer セッションを探す

直近 30 日間の Cursor セッションを一覧表示するか、現在のワークスペースに絞り込みます：

```sh
agent-dump list --days 30 --query 'provider:cursor'
agent-dump list --days 30 --query 'provider:cursor path:.'
```

各項目にはタイトル、一致したワークスペースディレクトリ、および `cursor://<composer-id>` URI が表示されます（旧来の `cursor://<request-id>` も同じセッションへ解決されます）。

## チャット履歴を構造化 JSON にエクスポート

`YOUR_COMPOSER_ID` を一覧に表示された実際の ID に置き換えて実行します：

```sh
agent-dump export 'cursor://YOUR_COMPOSER_ID' --format json --output ./exports
```

メタデータ、メッセージ本文、記録済みトークン統計を含む正規化 JSON が `./exports/cursor/<composer-id>.json` に書き出されます：

```json
{
  "id": "8821c4e0",
  "title": "Refactor auth middleware",
  "directory": "/Users/dev/app",
  "stats": {
    "message_count": 12,
    "total_input_tokens": 18420,
    "total_output_tokens": 2150
  },
  "messages": [
    {
      "role": "user",
      "parts": [{ "type": "text", "text": "Why does token refresh loop on 401?" }]
    }
  ]
}
```

## 読みやすいテキスト出力やターミナル閲覧

Cursor は `json` と `print` 形式に対応しています（`--format markdown` や `--format raw` を指定すると非対応の診断を返します）。読みやすいテキストをファイルに保存したり、ターミナル上で対話検索したりするには次を実行します：

```sh
# 読みやすい対話ログをファイルへ保存
agent-dump 'cursor://YOUR_COMPOSER_ID' > ./exports/cursor-chat.md

# ターミナルリーダーで対話的に閲覧・検索
agent-dump browse --days 30 --query 'provider:cursor'
```

## カスタムディレクトリとトラブルシューティング

Agent Dump は `CURSOR_DATA_PATH/globalStorage/state.vscdb` を優先して参照し、未設定時は各 OS の既定 `User` ディレクトリを探します：

- **macOS**：`~/Library/Application Support/Cursor/User`
- **Windows**：`%APPDATA%\Cursor\User`
- **Linux**：`${XDG_CONFIG_HOME:-~/.config}/Cursor/User`

セッションが見つからない場合は、`agent-dump providers` で認識されたデータベースパスを確認し、`--days 90` で期間を広げるか、`path:.` を外して試してください（作業ディレクトリは該当 Composer を参照する `workspaceStorage/*/workspace.json` から取得されます）。

続けて [Search AI Coding History（英語）](/guides/search-ai-coding-history/) や [Hand off context to an AI agent（英語）](/guides/handoff-context-to-ai-agent/) も参照してください。
