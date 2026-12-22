# MCP のドキュメント

psynive の人格を汎用エージェントに MCP で載せるサーバーと、人格を作るホストのスキル（どちらもこのリポジトリの外で作る）の仕様、設計判断、残タスクを持つ。全体の案内は [ドキュメント一覧](../README.md) にある。

| 文書 | 中身 |
| --- | --- |
| [spec.md](spec.md) | MCP サーバーの仕様（役割と線、起動、プロトコル、ツール、通常のターン、覚え書き、忘却、失敗、記録、説明文） |
| [skill.md](skill.md) | 作者がホストの AI と話しながら人格を作るホストのスキル |
| [decisions.md](decisions.md) | MCP サーバーとスキルの設計判断、採らなかった形 |
| [tasks.md](tasks.md) | MCP にまだつないでいない応答の材料と、サーバーで決めること |

`memnive` に載せた形の[構成図](architecture.svg)は、[architecture.py](architecture.py) から生成する。

## 関連する領域

- 家の解決（`Home`）と会話の入口（`Conversation`）は [Core の仕様の 4](../core/spec.md#4-入口) にある。
- 人格の作成・背景の追記・削除とリセット・学び・取り消し・点検のコマンドは [Operation](../operation/README.md) にある。
