# MCP の残タスク

実装済みの動きは [MCP の仕様](spec.md) に、設計判断と理由は [MCP の設計判断](decisions.md) の 6・7・8 節にある。

## 1. 実装済みの項目（Core・MCP サーバー）

`psynive-mcp` は Core の `Conversation` を使って次の機能を提供する。

- **背景**: `turn_context` の独立した節として渡す（フェンス囲み、`occurred_at` 任意、`scope` 非表示）。
- **記憶を引く入口と背景の知識**: 読取り専用ツール `memory_read`（`action`: `search` / `find` / `context` / `knowledge`）。応答用 ref（`r_`）と忘却用 ref（`m_`）を分離。
- **意味の検索**: `models.json` の `vector` 節と連動（起動時検証、`vector.api_key_env` のマスク、`mcp.log` への `semantic` 状態記録）。
- **文字予算**: `--belief-budget` 起動オプション（既定 `None`）。
- **文脈の形**: 1 つの文（Markdown テキスト）のまま維持。
- **複数ユーザー向けの内部層分け**: `Dispatcher` を `Server` のトランスポート・ログから分離。
- **Hook 連携（Phase 0）**は Codex・Claude Code・Antigravity CLI に対応した。`--hook-managed` と `hook` を組み合わせ、ホストの会話ごとに文脈を注入し、Stop で発言と応答を保存する。忘却による保存停止をプロセス間で共有し、未送信分は役割別のキーと元の時刻で再送する。

- **作業フォルダによらない人格**: 既定の人格（`init --default`、`default.v1.json`）と、解決の結果を返す `resolve`。Hook は、`memnive` の忘却ツールを呼んだターンも保存から外す。

Core では Phase 1 として、`Conversation` の問いの埋め込みと `Learner` の知識抽出中に両 DB を閉じるようにした。発言と応答を 1 回のオープンで保存する `Conversation::commit_turn` も追加した。既存の Hook が使う個別の保存 API も引き続き使える。

Phase 2 では、`psynive-mcp` に標準入力の専用スレッド化と EOF / キュー上限超過時のキャンセル伝播（`forget` の `execute` / `cancel` は保護）、`memory_read` の `char_budget`（1000〜32000）、および `install` / `doctor` サブコマンドを追加した。

Phase 3 では、運用者が外部のスケジューラから `psynive-ops learn run` を起動して有効な学びを一巡できるようにし（[運用の仕様](../operation/spec.md#22-学び)の 2.2・3.1）、`psynive-mcp hook flush` と `mcp.log` のメタデータ限定競合・遅延メトリクスを追加した。

さらに `psynive` 側へ `crates/psynive-worker` を追加し、人格ごとに 1 プロセスで自動起動・30 秒アイドルで自動終了するオンデマンド一時常駐 Worker を実装した。MCP / Hook の会話サーフェスとは制御専用 IPC で分離したまま、Hook 未送信分の自動再送と設定済み学習（`knowledge` / `vector` / `reflection` / `consolidation`）を自動実行し、前面の対話開始時は実行中の `vector` をキャンセルして DB を譲る。

`learn vector` でも、`Learner` は対象を選んだ後に `persona.db` と `memory.db` を閉じて埋め込む。確定時に対話と競合しても、埋め込みを呼び直さずに確定だけを再試行する。

## 2. 残タスク

| 項目 | 残っていること |
| --- | --- |
| Windows Named Pipe | `crates/psynive-worker` のローカル IPC を Windows の名前付きパイプにも対応させる（現在は Unix のみ） |

`memnive` への組み込み（[MCP の設計判断](decisions.md)の 8）は、次の順で作る。

| 順 | 項目 | 残っていること |
| --- | --- | --- |
| 1 | 借りた DB で動く SDK | 外から渡された `memnive-core` の DB と、人格専用の Scope で、文脈、保存、覚え書き、忘却を通す。同じ DB のほかの Scope に触れない。単体の動きは変えない |
| 2 | `memnive` の Hook と Worker | 人格を作る・結ぶ・止める入口、開始時の文脈の問い合わせ、終了時の 1 組の保存、`memory_forget` を呼んだターンの除外、予約名の Scope を作業の対象から外す線 |
| 3 | `memnive` の道具 | Scope の ID ごとの対応を設定に持つ。`memory_read` で覚え書きと背景を読める範囲と、読ませる前の確かめ、覚え書きの保存、会話と覚え書きの忘却と下見。忘却の確認中の保存の停止、忘却の前に保存の待ちを片づけること |
| 4 | 人格の Scope を守る線 | Scope を ID で直接指す管理の操作、復元、遠隔への転送、Dashboard、JSONL の取込みと書出しからの除外。遠隔の構成で受けた忘却を、ローカルの控えにも効かせること。人格を使う前からある予約名の Scope の扱い。`memnive` の DB だけを前の時点に戻すと、`persona.db` に残った、原文のないターンも直近の 20 組に数え、残すはずの原文を片づけで消しうる。復元を断る線は、これも防ぐ |
| 5 | あとから足すもの | `persona.db` を含む復元、遠隔の構成、Codex と Antigravity CLI |

人格が持ち続けるものの形（同じ 8）は、いまの実装と次の点で違う。文脈の量は、下の順とは別に進められる。それ以外は、次の順で作る。

1. SDK: 借りた DB の形での学び
2. `memnive`: 学びを、Worker から動かす

| 項目 | 残っていること |
| --- | --- |
| 文脈の量 | ホストがすでに持っている今の会話を、文脈に足し直さない。長い貼り付けのある発言で、文脈が膨らまないようにする |
| 学び | 学びのあと、学びをオフにしたとき、学びがオンのときの片づけ（`release_turn_text` の `learning_enabled`）も、ここでつなぐ。いまは偽で固定である。SDK: 借りた DB の形に、内省とまとめる手順の 6 つの入口、長すぎる発言の中略、確立しない仮説の期限を足す（形と理由は 8）。`memnive`: 人格とのすべての会話が静かになったあとに、Worker が裏で動かす。人格ごとの許可と、Provider の設定。止まった理由と、待っている件数の表示、記録を消す入口。学びの途中で断られた片づけ（`Error::Leased`）は、失敗ではなく延期として扱う |
| 作業の Scope からの忘却 | 作業の Scope のないフォルダで、人格のターンを忘れる道を決める |

将来のチャット基盤で複数ユーザーを受け持つ場合は、通信・認証層で相手ごとの `Conversation` と `Embedding` を解決して `Dispatcher` へ渡す。stdio MCP は引き続き 1 起動 1 人とする。
