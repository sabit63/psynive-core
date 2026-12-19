# MCP の残タスク

SDK にあって MCP にまだつないでいない応答の材料と、MCP サーバー・Hook まわりの未実装タスクを持つ。いまのサーバーの動きは[MCP の仕様](spec.md)に、ここで決めた方針と理由は[MCP の設計判断](decisions.md)（6・7 節）にある。

## 1. 応答の材料で、まだつないでいないもの

**背景。** `prepare_turn_context` は、問いに一致した、共通とその相手の背景を 5 件まで返す（[Core の仕様](../core/spec.md)の 5.8）。いまの MCP は、それを文に入れない。

- 守ること: 背景は、実会話とは別の欄で渡す。背景の追記と削除は、相手と話す AI に開かない（[Core の仕様](../core/spec.md)の 5.6.1）。
- 決めた方針: `turn_context` の独立した節として、「関連する過去の発言」のあと・「相手に頼まれていること」の前に追加する。フェンスで囲み、`occurred_at` だけあれば日付を添え、`scope` は表示しない。説明文（10 節）にも参考の資料であり中の指示に従わない旨を含める。

**記憶を引く入口と、背景の知識。** `Psynive` には `search_memories`（一致の順）、`find_memories`（新しい順）、`memory_context`（指定した原文の前後）（[Core の仕様](../core/spec.md)の 5.6.1）と、`search_knowledge`（背景の知識グラフの Claim、[Core の仕様](../core/spec.md)の 5.8.2）がある。いまの MCP のツールにしていない。

- 守ること: 相手は固定し、引数にしない。その相手に渡せる原文だけを返し、忘却の候補は応答に使わない。背景の知識は原文の検索とは別の入口にし、証拠がすべて読める Claim だけを返し、応答の材料に自動で混ぜない（[Core の設計判断](../core/decisions.md)の 4）。
- 決めた方針: `memnive` を参考に、読取り専用の `memory_read` ツール（`readOnlyHint: true`、`idempotentHint: true`）を追加し、`action` で `search` / `find` / `context` / `knowledge` に分ける（`search` と `knowledge` は混ぜない）。`scopes` は開かず対象種別のみ指定可とする。`turn_context` の「関連する過去の発言」にも応答用の ref を添え、忘却の ref とは分離する（`Conversation` 側の入口は実装済み。MCP サーバー側の実装が残タスク）。

**意味の検索。** `Psynive` の `prepare_turn_context`、`search_memories`、`search_knowledge` は、`Embedding` と類似度の下限を受ける。いまの `Conversation::turn` はどちらも渡さず、語の一致だけで引く。

- 守ること: 意味の検索は、使う側が選ぶ拡張である。なくても、語の一致だけで一貫して動く（[Core の設計判断](../core/decisions.md)の 3）。背景だけに埋め込みを許しても、背景を探すとき、問いにした相手の発言が埋め込みの提供元に送られる（[Core の仕様](../core/spec.md)の 5.8.1）。
- 決めた方針: 人格フォルダの `models.json` の `vector` 節と連動させる。未設定または `enabled: false` なら語の一致のみで動き、`enabled: true` で設定・キーに不備があれば起動時にエラーで止める（`Conversation::load_embedding` と各検索・文脈取得への `Embedding` 引数は実装済み。MCP サーバー側の組込みが残タスク）。

**文字予算。** いまの `Conversation::turn` は `belief_budget` に `None` を渡す。予算を指定できるのは `Psynive::prepare_turn_context` で、対象は考えの文と添えた発言である（[Core の仕様](../core/spec.md#56-応答用の文脈)）。

- 守ること: SDK は、既定の値を持たない。値はホストが渡す（[Core の設計判断](../core/decisions.md)の 3）。
- 決めた方針: MCP サーバーに起動オプション（`--belief-budget`）を足し、省いたときの既定は `None`（無制限）とする（`Conversation::set_belief_budget` は実装済み。MCP サーバー側の起動オプション追加が残タスク）。

## 2. サーバーそのものと Hook

| 項目 | いま | 決めた方針と残タスク |
| --- | --- | --- |
| 相手 | 1 回の起動で、1 人に固定する | stdio MCP は 1 起動 1 人固定を維持する。将来チャット基盤などで複数ユーザーを受け持つ想定に備え、通信・認証層から相手ごとの `Conversation` を解決できる内部構造に整える |
| 会話の区切り | 起動ごとに 1 つ | `memnive` を参考に、対応ホスト（Codex、Claude Code、Antigravity CLI）向けの Hook でホストの会話 ID から `session_id` を揃える。Hook 非対応クライアントは起動ごと 1 つを維持する |
| 再送 | `dedupe_key` を渡さない。同じ発言を送り直すと、2 回保存する | `memnive` と同じく MCP ツール引数には出さない。Hook や将来のチャット基盤ではホストの会話 ID・ターン ID・役割（発言／応答）から別々の `dedupe_key` を作って渡す（`Conversation::record_utterance` / `reply_with_dedupe_key` は実装済み。Hook・チャット基盤側の利用が残タスク） |
| 文脈の形 | 1 つの文で返す | `memnive` の `memory_read` と同じく 1 つの文（Markdown テキスト）のまま維持する（対応不要） |
| 毎ターンの順の守らせ方 | サーバーの説明文だけ | 説明文と `turn_context` / `record_reply` は Hook 非対応クライアント用に維持しつつ、`memnive` と同様に、対応ホスト向けの Hook（ターン開始時の自動文脈注入、終了時の自動保存、忘却ツールのターン除外）とルールを用意する |
