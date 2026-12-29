---
layout: "../../../layouts/Guide.astro"
locale: "ja"
slug: "export-opencode-sessions"
category: "export"
order: 5
published: "2026-12-06"
updated: "2026-12-29"
title: "OpenCode セッションを Markdown・HTML・JSON に出力（1.x / 2.x）"
description: "ローカルの OpenCode 1.x / 2.x SQLite データベース（opencode.db）を読み取り専用で開き、セッションを Markdown・オフライン HTML・JSON へエクスポートする手順を解説。"
faq:
  - question: "Agent Dump は OpenCode 2.x に対応していますか？"
    answer: "はい。OpenCode 2.x の session_v2 / session_message テーブルと旧版 SQLite テーブルの両方に対応しています。同一セッション ID が共存する場合は V2 が優先され、migration.v1-v2 完了後は V2 のみを読み取るため削除済みセッションが再出現しません。"
  - question: "OpenCode のデータベースはどこにあり、別チャンネルの DB はどう指定しますか？"
    answer: "既定では $XDG_DATA_HOME/opencode または ~/.local/share/opencode 配下の opencode.db（Windows の旧 AppData パスにも対応）を読み取ります。環境変数 OPENCODE_DB にカスタムパスまたは相対ファイル名を指定すると別チャンネルの DB を参照できます。"
  - question: "OpenCode で --format raw を指定すると何が出力されますか？"
    answer: "SQLite 保存の OpenCode セッションでは、--format raw は OpenCode 再インポート用ファイルではなく正規化された .raw.json スナップショットを書き出します。閲覧用には --format markdown、スクリプト処理には --format json を使ってください。"
---

Agent Dump はローカルの OpenCode SQLite データベース（旧スキーマおよび OpenCode 2.x の `session_v2` に対応）を読み取り専用で開きます。`opencode.db` をロックしたり変更したりせずに、セッションの一覧・検索・閲覧・Markdown / JSON エクスポートが可能です。

```sh
npx @agent-dump/cli list --days 30 --query 'provider:opencode'
```

## インストールまたはインストールせずに実行

```sh
# macOS / Linux (Homebrew)
brew install xingkaixin/tap/agent-dump

# macOS / Linux (シェルインストーラー)
curl -sSfL https://github.com/xingkaixin/agent-dump/releases/latest/download/install.sh | sh

# インストールせずにすぐ実行 (Node.js 22+)
npx @agent-dump/cli list --days 30 --query 'provider:opencode'
```

Windows（Scoop）、`uv`、`npm` は[すべてのインストール方法](/ja/#install)を参照してください。インストールせずに `npx` で使う場合は、以降のコマンド先頭の `agent-dump` を `npx @agent-dump/cli` に置き換えて実行します。

## OpenCode セッションを一覧表示

直近 30 日間に更新されたセッションを表示するか、現在のリポジトリに絞り込みます：

```sh
agent-dump list --days 30 --query 'provider:opencode'
agent-dump list --days 30 --query 'provider:opencode path:.'
```

アクティブ・アーカイブ済みセッションの両方が `opencode://<session-id>` URI で表示されます。表示可能なメッセージがない空セッションは自動的にスキップされます。

## Markdown・オフライン HTML・JSON にエクスポート

`YOUR_SESSION_ID` を一覧の実際の ID に置き換えて実行します：

```sh
# Markdown にエクスポート
agent-dump export 'opencode://YOUR_SESSION_ID' --format markdown --output ./exports

# オフライン HTML としてブラウザで開く
agent-dump export 'opencode://YOUR_SESSION_ID' --format html --open --output ./exports

# Markdown と構造化 JSON を同時にエクスポート
agent-dump export 'opencode://YOUR_SESSION_ID' --format json,markdown --output ./exports

# ターミナルリーダーで閲覧・一括エクスポート
agent-dump browse --days 30 --query 'provider:opencode'
```

ファイルは `./exports/opencode/<session-id>.md` および `.json` に出力されます。入力トークン合計にはキャッシュ読み書きが含まれ、出力トークン合計には推論トークンが含まれます。

```markdown
# Session Dump

- URI: `opencode://5c4b3a12`

## 1. User

Can we check if local auth timeout is shorter than the gateway idle window?

## 2. Assistant

Yes: client auth timeout is 30s while gateway refresh sits at 45s. Aligning both removes the spurious retries.
```

## カスタムまたはチャンネル別データベースの指定

カスタムビルドや別チャンネルのデータベースを使う場合は `OPENCODE_DB` を指定します：

```sh
OPENCODE_DB=opencode-beta.db agent-dump list --days 30 --query 'provider:opencode'
```

相対パスは `$XDG_DATA_HOME/opencode`（または `~/.local/share/opencode`）配下として解決されます。明示したパスが存在しない場合は別 DB へ暗黙フォールバックせずエラーを返します。現在選択されているパスは `agent-dump providers` でいつでも確認できます。

続けて [トークン・コスト集計](/ja/guides/ai-coding-token-cost-stats/)、[履歴の全文検索とビューアー](/ja/guides/search-ai-coding-history/)、または [Save AI conversations to Obsidian（英語）](/guides/save-ai-conversations-to-obsidian/) も活用できます。
