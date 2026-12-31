# Core のドキュメント

`crates/psynive-core`（人格の状態と記憶を扱う Rust SDK）の仕様、設計判断、測定結果を持つ。全体の案内は [ドキュメント一覧](../README.md) にある。

| 文書 | 中身 |
| --- | --- |
| [spec.md](spec.md) | SDK の仕様（形、状態、入口、規則、守っていること、限界、未実装） |
| [decisions.md](decisions.md) | Core の設計判断、採らなかった形、見送ったもの |
| [experiments.md](experiments.md) | `psynive-verify` の使い方、測定結果と規模の見積もり |
| [learning-direction.md](learning-direction.md) | 学習・育成方針（`learning_direction`）の設計、Phase 1 仕様と検証結果 |

[構成図](architecture.svg) は [architecture.py](architecture.py) から生成する。ホストが記憶の DB を持つ場合は [借りた DB で動く人格](spec.md#借りた-db-で動く人格)を参照。相手をまたぐ変化を確かめる固定の 4 場面は [ドリフトの検査](decisions.md#8-ドリフトの検査) にある。`cargo test -p psynive-core --features drift` で通常の試験と一緒に流す。

## 関連する領域

- 人格の作成・背景の追記・削除とリセット・学びの実行・取り消し・点検は [Operation](../operation/README.md) にある。
