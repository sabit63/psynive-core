# psynive のドキュメント

導入と最初の 1 往復は [オフライン SDK Quick Start](../README.md#オフライン-sdk-quick-start)、ホストの記憶を使う場合は [SharedPersona の仕様](core/spec.md#借りた-db-で動く人格) を参照。

## SDK と運用の役割

| 領域 | 受け持つもの | 主な入口・対象 | 案内 |
| --- | --- | --- | --- |
| **core** | 人格の状態と規則、忘却、応答の材料、内省とまとめの仕組み | `crates/psynive-core`（`Home` / `Persona` / `Psynive` / `SharedPersona`） | [core](core/README.md) |
| **operation** | 人格の初期構築、背景の追記、削除とリセット、学びの実行、人手での取り消し、点検、忘却の後片付け | `crates/psynive-ops`（`psynive-ops` CLI） | [operation](operation/README.md) |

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
