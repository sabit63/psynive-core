# MCP の残タスク

方針が決まっており、まだ実装していない MCP 周辺（Hook・複数ユーザー展開）の残タスクを持つ。実装済みのサーバーの動きは[MCP の仕様](spec.md)に、設計判断と理由は[MCP の設計判断](decisions.md)（6・7 節）にある。

## 1. 実装済みの項目（Core・MCP サーバー）

以下は `psynive-core`（`Conversation`）と `psynive-mcp` の両方に実装済みである。

- **背景**: `turn_context` の独立した節として渡す（フェンス囲み、`occurred_at` 任意、`scope` 非表示）。
- **記憶を引く入口と背景の知識**: 読取り専用ツール `memory_read`（`action`: `search` / `find` / `context` / `knowledge`）。応答用 ref（`r_`）と忘却用 ref（`m_`）を分離。
- **意味の検索**: `models.json` の `vector` 節と連動（起動時検証、`vector.api_key_env` のマスク、`mcp.log` への `semantic` 状態記録）。
- **文字予算**: `--belief-budget` 起動オプション（既定 `None`）。
- **文脈の形**: 1 つの文（Markdown テキスト）のまま維持。
- **複数ユーザー向けの内部層分け**: `Dispatcher` を `Server` のトランスポート・ログから分離。

## 2. 未実装の残タスク（Hook・複数ユーザー展開）

| 項目 | いま | 決めた方針と残タスク |
| --- | --- | --- |
| 会話の区切り（Hook） | 起動ごとに 1 つ | `memnive` を参考に、対応ホスト（Codex、Claude Code、Antigravity CLI）向けの Hook でホストの会話 ID から `session_id` を揃える。Hook 非対応クライアントは起動ごと 1 つを維持する |
| 毎ターンの順の守らせ方（Hook・ルール） | サーバーの説明文だけ | 説明文と `turn_context` / `record_reply` は Hook 非対応クライアント用に維持しつつ、`memnive` と同様に、対応ホスト向けの Hook（ターン開始時の自動文脈注入、終了時の自動保存、忘却ツールのターン除外と忘却状態のプロセス間共有）とルールを用意する |
| 再送（`dedupe_key`） | MCP ツールには出さず、`Conversation::record_utterance` / `reply_with_dedupe_key` は実装済み | Hook や将来のチャット基盤でホストの会話 ID・ターン ID・役割（発言／応答）から別々の `dedupe_key` を作って渡す |
| 複数ユーザー対応（将来のチャット基盤） | stdio MCP は 1 起動 1 人固定 | 通常の MCP エージェント利用は 1 人固定を維持する。将来チャット基盤などで複数ユーザーを受け持つ際に、通信・認証層から相手ごとの `Conversation`（と `Embedding`）を解決して `Dispatcher` へ渡す |
