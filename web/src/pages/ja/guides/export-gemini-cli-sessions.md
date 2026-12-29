---
layout: "../../../layouts/Guide.astro"
locale: "ja"
slug: "export-gemini-cli-sessions"
category: "export"
order: 4
published: "2026-12-29"
updated: "2026-12-29"
title: "Gemini CLI セッションを Markdown・HTML・JSON に出力"
description: "ローカルの ~/.gemini/tmp から Google Gemini CLI の対話とサブエージェント履歴を Markdown・オフライン HTML・構造化 JSON・raw に読み取り専用エクスポート。API キー不要。"
faq:
  - question: "Gemini CLI のローカル履歴はどこに保存されていますか？"
    answer: "Gemini CLI は ~/.gemini/tmp/<project>/chats/*.jsonl（および旧形式の *.json）に会話を保存し、サブエージェント履歴は chats/<parent-session-id>/ に置かれます。カスタムディレクトリを使う場合は .gemini を含む親ディレクトリを GEMINI_CLI_HOME に指定してください。"
  - question: "Gemini CLI の rewind や JSONL パッチ履歴にも対応していますか？"
    answer: "はい。$set・$patch・$rewindTo を含む JSONL レコードを順にリプレイするため、実際の会話状態に一致した Markdown・HTML・JSON が出力されます。旧 .json が .jsonl として再開されている場合は .jsonl のみを読み込みます。"
  - question: "思考サマリーやトークン数も保持されますか？"
    answer: "はい。思考サマリーは推論パートに正規化され、ツール呼び出しは functionResponse 結果と紐づきます。入力トークンにはキャッシュとツール用プロンプト、出力トークンには思考トークンが含まれます。"
---

Agent Dump はローカルの `~/.gemini/tmp` から Google Gemini CLI の対話履歴を読み取り専用で読み込み、Markdown・オフライン HTML・構造化 JSON・raw ファイルとしてエクスポートできます。すべてローカルで完結し、Google API キーは不要です。

```sh
npx @agent-dump/cli list --days 30 --query 'provider:gemini-cli'
```

## インストールまたはインストールせずに実行

```sh
# macOS / Linux (Homebrew)
brew install xingkaixin/tap/agent-dump

# macOS / Linux (シェルインストーラー)
curl -sSfL https://github.com/xingkaixin/agent-dump/releases/latest/download/install.sh | sh

# インストールせずにすぐ試す (Node.js 22+)
npx @agent-dump/cli list --days 30 --query 'provider:gemini-cli'
```

Windows（Scoop）・`uv`・`npm` などその他の手順は[すべてのインストール方法](/ja/#install)を参照してください。

## Gemini CLI セッションを一覧表示

直近 30 日間のセッションを表示するか、`--here` で現在のプロジェクトに絞り込みます：

```sh
agent-dump list --days 30 --query 'provider:gemini-cli'
agent-dump list --here --days 30 --query 'provider:gemini-cli'
```

作業ディレクトリは `tmp/<project>/.project_root` から解決され、`chats/<parent-session-id>/` 配下のサブエージェント履歴も個別の `gemini-cli://<session-id>` として一覧に表示されます。

## Markdown・HTML・JSON・raw にエクスポート

`YOUR_SESSION_ID` を一覧に表示された実際の ID に置き換えて実行します：

```sh
# Markdown にエクスポート
agent-dump export 'gemini-cli://YOUR_SESSION_ID' --format markdown --output ./exports

# オフライン HTML としてブラウザで開く
agent-dump export 'gemini-cli://YOUR_SESSION_ID' --format html --open --output ./exports

# Markdown と構造化 JSON を同時にエクスポート
agent-dump export 'gemini-cli://YOUR_SESSION_ID' --format json,markdown --output ./exports

# ターミナルリーダーで閲覧・一括エクスポート
agent-dump browse --days 30 --query 'provider:gemini-cli'
```

ファイルは `./exports/gemini-cli/<session-id>.md`・`.html`・`.json` に保存されます。元のチャットファイルをそのままコピーしたい場合は `--format raw` を指定してください。

## カスタムパスとトラブルシューティング

- Agent Dump は `GEMINI_CLI_HOME/.gemini/tmp`、次に `~/.gemini/tmp` の順で探索します。`GEMINI_CLI_HOME` には `.gemini/tmp` ではなく **`.gemini` を含む親ディレクトリ** を指定してください。
- `agent-dump providers` を実行すると、認識されている Gemini CLI のルートパスを確認できます。
- `sessionId` がないファイルやメッセージが空のチャットは自動的にスキップされます。

続けて[AI コーディング履歴の全文検索とビューアー](/ja/guides/search-ai-coding-history/)や[トークン・コスト集計](/ja/guides/ai-coding-token-cost-stats/)も参照してください。
