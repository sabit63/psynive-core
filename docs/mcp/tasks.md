# MCP の残タスク

実装済みの動きは [MCP の仕様](spec.md) に、設計判断と理由は [MCP の設計判断](decisions.md) の 6・7 節にある。

## 1. 実装済みの項目（Core・MCP サーバー）

`psynive-mcp` は Core の `Conversation` を使って次の機能を提供する。

- **背景**: `turn_context` の独立した節として渡す（フェンス囲み、`occurred_at` 任意、`scope` 非表示）。
- **記憶を引く入口と背景の知識**: 読取り専用ツール `memory_read`（`action`: `search` / `find` / `context` / `knowledge`）。応答用 ref（`r_`）と忘却用 ref（`m_`）を分離。
- **意味の検索**: `models.json` の `vector` 節と連動（起動時検証、`vector.api_key_env` のマスク、`mcp.log` への `semantic` 状態記録）。
- **文字予算**: `--belief-budget` 起動オプション（既定 `None`）。
- **文脈の形**: 1 つの文（Markdown テキスト）のまま維持。
- **複数ユーザー向けの内部層分け**: `Dispatcher` を `Server` のトランスポート・ログから分離。
- **Hook 連携（Phase 0）**は Codex・Claude Code・Antigravity CLI に対応した。`--hook-managed` と `hook` を組み合わせ、ホストの会話ごとに文脈を注入し、Stop で発言と応答を保存する。忘却による保存停止をプロセス間で共有し、未送信分は役割別のキーと元の時刻で再送する。

Core では Phase 1 として、`Conversation` の問いの埋め込みと `Learner` の知識抽出中に両 DB を閉じるようにした。発言と応答を 1 回のオープンで保存する `Conversation::commit_turn` も追加した。既存の Hook が使う個別の保存 API も引き続き使える。

Phase 3 では、運用者が外部のスケジューラから `psynive-ops learn run` を起動し、有効な学びの処理を一巡できるようにした（[運用の仕様](../operation/spec.md#22-学び)の 2.2・3.2）。MCP サーバーは学びを起動しない。

## 2. 残タスク

| 項目 | 残っていること |
| --- | --- |
| `learn vector` | `memnive-core` で Vector の予約と結果の確定を分け、保存用の埋め込み呼出し中も DB を閉じる |
| `install` / `doctor` | 現在は手動の MCP・Hook 設定について、導入と設定の診断を支援する |
| EOF でのキャンセル | 標準入力が閉じたら、処理中の呼出しにもキャンセルを伝える |
| `charBudget` | 考えの文字数を制限する `--belief-budget` に加え、返す文の文字数を制御する |
| Worker（条件付き） | 短い DB 操作と `learn run` で運用した結果、常駐処理が必要と分かった場合に検討する |

将来のチャット基盤で複数ユーザーを受け持つ場合は、通信・認証層で相手ごとの `Conversation` と `Embedding` を解決して `Dispatcher` へ渡す。stdio MCP は引き続き 1 起動 1 人とする。
