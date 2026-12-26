# Operation のドキュメント

人格を用意し、育て、直し、点検する運用機能（`crates/psynive-ops` の `psynive-ops` CLI）の仕様と設計判断を持つ。全体の案内は [ドキュメント一覧](../README.md) にある。

| 文書 | 中身 |
| --- | --- |
| [spec.md](spec.md) | `psynive-ops` の引数・出力・終了コードと、初期構築・背景の追記・削除とリセット・確かめ・学び・取り消し・点検・後片付けの手順、まだない機能 |
| [decisions.md](decisions.md) | 運用の入口、初期構築、削除とリセット、忘却の後片付け、学びの実行管理の設計判断 |

`background add` は背景の保存で完了する。学びを進める場合は [モデルの設定](spec.md#210-モデルの設定) を済ませ、`psynive-ops help learn` と [処理別の書式](spec.md#22-学び) で引数を確認する。

## 関連する領域

- SDK 本体の規則と状態は [Core](../core/README.md) にある。
