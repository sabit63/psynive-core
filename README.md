# psynive-core

> Rust core library and CLI for stateful, evolving AI personas backed by memory.

記憶と経験から変わり、育つ AI 人格の状態・規則・応答材料を扱う Rust コアライブラリと運用・検証ツールのワークスペースです。

会話や背景の原文・知識グラフの記憶は [`memnive-core`](https://github.com/sabit63/memnive-core)（`memory.db`）に持ち、人格の状態（`Seed`・考え・証拠の台帳・価値観・忘却の控え・履歴・リース）と更新規則を `psynive-core`（`persona.db`）が受け持ちます。

## 特徴と役割分担

- **コアが守る線**: 人格の続く状態を変えてよい条件（証拠の多様性・反証・係争・例外・忘却・版照合）と、だれの材料をだれに渡してよいかを守ります。ある相手との会話の原文を別の相手へ渡しません。
- **ホスト AI に委ねる線**: 応答の生成や材料の解釈は使う側（ホスト）に委ねます。内省・経験則のまとめ・意味検索・知識グラフは使う側が選ぶ拡張であり、モデルを呼ばない基本機能だけでも動作します。
- **単体では** `<home>/personas/<id>/` に `persona.db` と `memory.db`（および任意の `models.json`）を配置します。
- **ホストの記憶を共有する場合は** [`SharedPersona`](docs/core/spec.md#借りた-db-で動く人格) がホストの DB を借り、人格専用の Scope に原文を保存します。人格ごとの状態は `persona.db` に持ちます。

## ワークスペース構成

| クレート | 役割 | 主な入口・対象 |
| --- | --- | --- |
| [`crates/psynive-core`](crates/psynive-core) | 人格の状態・規則・忘却・応答材料・内省とまとめを提供する Rust コアライブラリ | `Home` / `Persona` / `Psynive` / `SharedPersona` |
| [`crates/psynive-ops`](crates/psynive-ops) | 人格の作成・背景の追記・削除とリセット・学びの実行・人手での取り消し・点検・忘却の後片付けを行う運用 CLI | `psynive-ops` |
| [`crates/psynive-verify`](crates/psynive-verify) | 55 本の台本による応答変化・内省・まとめの測定と集計を行う検証 CLI | `psynive-verify` |

## 動作環境・ビルドとテスト

`rust-toolchain.toml` で Rust `1.101.0`（Edition 2024、`clippy` / `rustfmt`）を指定しています。

```sh
# ワークスペース全体のテスト（モデルを呼ばない固定試験）
cargo test

# 相手をまたぐ変化を確かめるドリフト検査を含めて実行
cargo test -p psynive-core --features drift

# Clippy / フォーマット確認
cargo clippy --workspace --all-targets
cargo fmt --all -- --check
```

## Git 依存でライブラリを導入する

このワークスペースは [Cargo.toml](Cargo.toml) で `publish = false` を指定しています。利用側の `Cargo.toml` に次の依存を加え、`rev` を使うコミットのハッシュに置き換えてください。

```toml
[dependencies]
psynive-core = { git = "https://github.com/sabit63/psynive-core", rev = "<コミットハッシュ>" }
serde_json = "1"
tempfile = "3"
```

`SharedPersona::open` にホストの `Arc<Core>` を渡す場合は、型が一致するよう、ホスト側の `memnive-core` も選んだコミットの `[workspace.dependencies]` と同じ Git URL・リビジョンに揃えてください。

### オフライン Quick Start

依存を取得したあとはモデルも API キーも不要です。次の例を `src/main.rs` に置き、`cargo run --offline` で実行します。[ライブラリの使用例](crates/psynive-core/src/lib.rs) と同じく、埋め込みに `None` を渡し、発言が文脈に入ったことを確かめて固定の応答を保存します。終了時に一時ディレクトリごと削除します。

```rust
use psynive_core::{Cancel, Home, Persona, Seed, TurnContextInput, TurnInput, UtteranceInput};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let home = Home::resolve(Some(temp.path()))?;
    let cancel = Cancel::new();
    let seed: Seed = serde_json::from_str(r#"{
        "name": "Mira", "profile": "A garden guide", "beliefs": []
    }"#)?;
    let persona = Persona::create(&home, "mira", &seed, &[], None, &cancel)?;

    persona.operate(|sdk| {
        let message = UtteranceInput {
            partner_id: "alex".into(),
            session_id: "garden".into(),
            text: "I planted basil.".into(),
            occurred_at: 1_700_000_000_000,
            dedupe_key: Some("message-1".into()),
        };
        let trace = sdk.record_utterance(&message, &cancel)?;
        let context = sdk.prepare_turn_context(&TurnContextInput {
            partner_id: message.partner_id.clone(),
            session_id: message.session_id.clone(),
            query: message.text,
            belief_budget: None,
            min_similarity: None,
            preferred_directory: None,
            lexical_filter: None,
        }, None, &cancel)?;
        assert!(context.recent.iter().any(|m| m.input_id == trace.input_id));
        sdk.record_turn(&TurnInput {
            partner_id: message.partner_id,
            session_id: message.session_id,
            text: "How much sun does it get?".into(),
            occurred_at: message.occurred_at + 1_000,
            dedupe_key: Some("reply-1".into()),
        }, &cancel)?;
        Ok(())
    })?;
    Ok(())
}
```

## CLI の基本的な使い方

### 運用 CLI（`psynive-ops`）

リポジトリのルートで、未使用の人格 ID を指定します。作成・一覧・文脈の確認にはモデルを使いません。

```sh
# 人格の作成
cargo run -p psynive-ops -- create --seed crates/psynive-verify/scripts/seed.json --persona aoi

# 人格一覧・状態の確認
cargo run -p psynive-ops -- ls
cargo run -p psynive-ops -- inspect context --persona aoi --partner alice --query "こんにちは"
```

内省を試すには、[モデルの設定](docs/operation/spec.md#210-モデルの設定) に従って人格の `models.json` で `reflection` を有効にし、指定した環境変数に API キーを設定します。未処理の発言があるとモデルに材料を送ります。作成直後は対象がありません。

```sh
cargo run -p psynive-ops -- learn reflection --persona aoi
```

詳細は [運用の仕様](docs/operation/spec.md) を参照してください。

### 検証 CLI（`psynive-verify`）

この例では `ANTHROPIC_API_KEY` または `ANTHROPIC_AUTH_TOKEN` が必要です。台本や人格の材料を外部 API に送信し、課金が発生し得ます。出力先の同名の作業用人格は作り直すため、専用のフォルダを使ってください。

```sh
cargo run -p psynive-verify -- run \
  --seed crates/psynive-verify/scripts/seed.json \
  --out reports/preference \
  --model claude-haiku-5-5 \
  --reflection-effort high \
  crates/psynive-verify/scripts/01-preference.json
```

詳細は [測定結果と検証 CLI の使い方](docs/core/experiments.md#9-測定条件と注意点) を参照してください。

## ドキュメント

全体の案内は [docs/README.md](docs/README.md) にあります。

- **Core（ライブラリ）**: [案内](docs/core/README.md) / [仕様](docs/core/spec.md) / [設計判断](docs/core/decisions.md) / [測定結果・検証 CLI](docs/core/experiments.md)
- **Operation（運用）**: [案内](docs/operation/README.md) / [仕様](docs/operation/spec.md) / [設計判断](docs/operation/decisions.md)

## ライセンス

[MIT License](LICENSE-MIT) または [Apache License, Version 2.0](LICENSE-APACHE) のいずれかを選択できます。
