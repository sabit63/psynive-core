# psynive のドキュメント

psynive の文書は、役割に応じて **`core`**・**`operation`**・**`mcp`** の 3 領域に分けて持つ。各領域のフォルダに、仕様や設計判断をまとめている。

## 3 つの領域と線

| 領域 | 受け持つもの | 主な入口・対象 | 案内 |
| --- | --- | --- | --- |
| **core** | 人格の状態と規則、忘却、応答の材料、内省とまとめの仕組み | `crates/psynive-core`（`Home` / `Persona` / `Conversation` / `Psynive`） | [core](core/README.md) |
| **operation** | 人格の初期構築、背景の追記、削除とリセット、学びの実行、人手での取り消し、点検、忘却の後片付け | `crates/psynive-ops`（`psynive-ops` CLI） | [operation](operation/README.md) |
| **mcp** | 相手と話す汎用エージェント向けの MCP サーバーと、人格を作るホストのスキル | このリポジトリの外（`psynive-mcp`） | [mcp](mcp/README.md) |

- 相手と話す AI の入口（`mcp`）と、人格を用意し育て直す運用（`operation`）は分ける。
- どちらも `core` が持つ入口（会話は `Conversation`、運用は `Home`・`Persona`・`Psynive`）を使う薄いアダプタである。

## 構成

### `core/`（SDK）

| 文書 | 中身 |
| --- | --- |
| [core/spec.md](core/spec.md) | `psynive-core` の仕様（形、状態、入口、規則、守っていること、限界、未実装） |
| [core/decisions.md](core/decisions.md) | Core の設計判断、採らなかった形、見送ったもの |
| [core/experiments.md](core/experiments.md) | `crates/psynive-verify` の使い方、測定結果と規模の見積もり |

### `operation/`（運用）

| 文書 | 中身 |
| --- | --- |
| [operation/spec.md](operation/spec.md) | `psynive-ops` の仕様と、初期構築・背景の追記・削除とリセット・確かめ・学び・取り消し・点検・後片付けの手順、まだない機能 |
| [operation/decisions.md](operation/decisions.md) | 運用と初期構築の設計判断、採らなかった形 |

### `mcp/`（MCP サーバー・スキル）

| 文書 | 中身 |
| --- | --- |
| [mcp/spec.md](mcp/spec.md) | MCP サーバーの動き（起動、プロトコル、ツール、ターン、覚え書き、忘却、記録、説明文） |
| [mcp/skill.md](mcp/skill.md) | 作者がホストの AI と話しながら人格を作るホストのスキル |
| [mcp/decisions.md](mcp/decisions.md) | MCP サーバーとスキルの設計判断、採らなかった形 |
| [mcp/tasks.md](mcp/tasks.md) | MCP にまだつないでいない材料と、サーバーで決めること |
