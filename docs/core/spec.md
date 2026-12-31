# psynive-core の仕様

この文書は、人格と記憶をどう持ち、どの条件で更新し、応答に何を渡すかを記す。
対象は、`crates/psynive-core/src/` の Rust SDK と、[内省とまとめの指示文・返答スキーマ](../../crates/psynive-core/prompts/)である。

- 設計の理由は[Core の設計判断](decisions.md)に、測った結果は[測った結果](experiments.md)にある。
- 運用のコマンドは[運用の仕様](../operation/spec.md)にある。

## 目次

1. [目的と、SDK の線](#1-目的とsdk-の線)
2. [形](#2-形)
3. [状態](#3-状態)
4. [入口](#4-入口)
5. [規則](#5-規則) — [5.1 Belief の状態](#51-belief-の状態) / [5.2 提案の検査](#52-提案の検査) / [5.3 取って代わる関係](#53-取って代わる関係) / [5.4 人格自身の経験則と、まとめる手順](#54-人格自身の経験則とまとめる手順) / [5.5 Value の段階のずれ](#55-value-の段階のずれ) / [5.6 応答用の文脈](#56-応答用の文脈) / [5.6.1 記憶を引く](#561-記憶を引く) / [5.7 覚え書き](#57-覚え書き) / [5.8 背景](#58-背景) / [5.8.1 モデルの設定と送信の範囲](#581-モデルの設定と送信の範囲) / [5.8.2 背景の知識グラフ](#582-背景の知識グラフ) / [5.9 内省の手順](#59-内省の手順) / [5.10 忘却](#510-忘却) / [5.11 人の手で取り消す操作](#511-人の手で取り消す操作)
6. [守っていること](#6-守っていること)
7. [分かっている限界](#7-分かっている限界)
8. [確かめていないこと](#8-確かめていないこと)
9. [作っていないもの](#9-作っていないもの)

## 1. 目的と、SDK の線

`psynive-core` は、人格を、経験の中で変わり、育つものとして持つ SDK である。

SDK が守るのは、人格の続く状態を変えてよい条件と、だれの材料を、だれに渡してよいかである。渡した材料をどう読み、今回どう振る舞うかは、ホストの AI に委ねる。SDK は、材料を、先に解釈して完成した文にしない。先に隠さない。人格と記憶は、かっちりしたデータモデルにしない。文のまま持てるものは、文のまま持つ。

状態を変える提案は、ホストが組んでも、拡張の内省が組んでも、同じ検査を通る。拡張を使わなければ、モデルは呼ばない。

## 2. 形

![psynive-core の構成。ホストと SDK の入口、検査を通して人格の状態を変える道と、記憶を育てる道を、2 つの DB とともに示す図](architecture.svg)

緑はモデルを呼ばない部分、紫はホストが渡したモデルを呼ぶ拡張、青はホストが担う部分である。「LLM」の印は、文を作るモデルの呼出しにだけ付ける。

内省とまとめる手順の提案は、検査を通して、`persona.db` に反映する。埋め込みと背景の知識グラフは、この検査を通さず、`memory.db` に書く。原文を引く入口と、背景の知識を引く入口は、分けている。

図は、`python3 docs/core/architecture.py docs/core/architecture.svg` で作り直す。

- **人格の記憶の置き場は、2 通りある。** 単体では、次の項のとおり、人格のフォルダの `memory.db` を SDK が開く。この文書の `memory.db` についての記述は、断らない限り、単体の形のものである。ホストが `memnive-core` の DB を持つときは、SDK はその DB を借りて、人格専用の Scope に書く（4 の「借りた DB で動く人格」）。
- **1 つのフォルダに、1 つの人格を持つ。** `Psynive` は、人格の状態を持つ `persona.db` と、原文、Vector、知識グラフを持つ `memnive-core` の `memory.db` を開く。`memory.db` は、排他で開く。別のプロセスが開いていて開けなかったときは、`Error::is_in_use` が真になる。2 つの DB にまたがる、1 つのトランザクションはない。
- **SDK の操作はすべて同期である。** キャンセルできる操作は `Cancel` を受け取る。tokio 上のホストは、`Psynive` の操作と、`VectorSettings`・`GeneratorSettings`・`KnowledgeSettings` の `build` で作る HTTP の部品の構築・呼出し・破棄を、`spawn_blocking` などで非同期タスクの実行スレッドの外で行う。非同期タスクから HTTP の部品を使うと panic する。`GeneratorSettings::build` で作る生成器は、そこで破棄しても panic する。
- **Scope は、だれに渡してよいかと、どう使う材料かで分ける。** 会話は相手ごとに、前後のやり取りをたどれる形で持つ。覚え書きはその相手に毎回全部渡す。背景は共通と相手ごとに持ち、必要なものを検索して渡す。
- **Scope の管理は SDK が担う。** 名前と、どの相手のものかを SDK が持ち、必要なときに作る。ホストにも作者にも、Scope の作成、改名、削除、一括消去を開かない。Scope の ID と記憶を操作する `Core` は渡さない。借りた DB の形では、DB を持つのはホストであり、SDK は、その人格の Scope の ID と用途をホストに知らせる。ホストは、その Scope に、SDK を通さずに書かず、消さない。会話を忘れるときは、必ず人格側の忘却を通す（5.10）。借りた DB の原文だけを片づける規則は、4 の「借りた DB で動く人格」による。
- **相手をまたぐ範囲。** ある相手との会話の原文を、別の相手への応答の材料に渡さない。経験から生じた共通の考えや価値観と、共通の背景は、別の相手への応答にも渡りうる。
- **作業をまたぐ範囲。** 同じ相手との会話は、どの作業フォルダのものも、同じ経験として扱う。会話に、作業や場の区別はない。ホストの AI が外の記憶を読んでも、SDK はそれを取り込まない（[Core の設計判断](decisions.md)の 1）。
- **版は、2 種類ある。** 単体の `persona.db` のスキーマ版は `PRAGMA user_version`（`SCHEMA_VERSION = 2`）、人格の状態の版は `state_version` である。新規作成では表の作成と同じトランザクションで版を記録する。版 0 の旧形式の単体 DB は、書込み可能な形で開くときに `generation_id` を補い、欠けている `removed_piece_belief` と `removed_piece_value` を作り、同じトランザクションで版 2 に移行する。新版、非互換の版 1、旧形式と識別できない表のある版 0 は、DB を変更せずに `Error::UnsupportedSchema` で拒む。
- **人格の世代。** `persona.generation_id` は Seed の初回取り込みで発行する UUID である。同じ DB を開き直しても変わらない。同じ ID の再作成やリセットでは新しく発行する。単体・共有とも、書込み可能な形で開くときに列の欠落や空文字を補い、既存の人格に一度だけ UUID を発行する。世代を照合しない旧版と新版を同じ人格で混在させると、リセット前の処理を拒めない。更新時は全ワーカーを停止し、同じ版にそろえてから再開する。
- **人格の DB の設定。** `Psynive::open` は `persona.db` が WAL モードでないときだけ `PRAGMA journal_mode = WAL` を実行し、接続ごとに待ち時間（`busy_timeout`）5 秒、問い合わせ計画の安定化（QPSG）、`synchronous = FULL`、`foreign_keys = ON`、`secure_delete = ON` を設定する。新しく作る表はすべて `STRICT` とし、複合主キーまたは整数以外の主キーを持つ表には `WITHOUT ROWID` も付ける。
- **識別子。** 人格の `persona_id` は `[a-z0-9][a-z0-9_-]{0,39}` に限る。形が違えば `Error::Invalid("persona_id")` を返す。`Seed.name` は人格の ID とは別で、同じ名前の人格を別の ID で作れる。相手の `partner_id` と、会話の `session_id` は、英小文字、数字、`_`、`-` の 1〜40 字である。会話は、相手と会話の ID の組で区別する。原文は `InputId` で指す。`TraceId` と `BeliefId` は、人格の DB ごとの整数である。削除後も、使い回さない。相手の ID が人格の名前と同じなら、発言も応答も保存せず、`Error::Invalid("partner_id")` を返す。原文は話し手を名前で持ち、その名前のまま、応答用の文脈に入る。同じ名前だと、だれの発言かを区別できないためである。内省には、話し手を相手か人格かで渡す（5.9）。
- **時刻。** 発言と覚え書きの `occurred_at` は、ホストが渡す。背景の `occurred_at` は、任意である。作成や処理の時刻は、SDK が DB の時計で記録する。単位は、UTC の Unix ミリ秒である。
- **モデルの呼出しは、拡張である。** ホストは、用途ごとにモデルと有効・無効を指定できる（5.8.1）。応答の生成は、ホストが担う。

| ホストがしていること | 人格に起きること | モデルの呼出し |
|---|---|---|
| Seed の取り込み、発言などの保存、応答の材料 | Seed のまま変わらない。直近の会話、前の会話の原文、語の一致の検索、覚え書き、背景が届く | なし |
| ＋ `apply_proposal` | 相手の考えが確立し、価値観の段階がずれる。共通の考えも、直接作れる。忘却と人の操作が、その状態に及ぶ | なし |
| ＋ 内省とまとめる手順の材料（`prepare_reflection`、`prepare_consolidation`） | ホストが、同じ材料を自分のモデルに渡し、返答を同じ規則で適用できる | SDK はなし。ホストが呼ぶ |
| ＋ 内省（5.9） | 相手の発言から、モデルが提案を組む | 内省 |
| ＋ まとめる手順（5.4） | 相手ごとの考えから、人格自身の経験則を作る | まとめる手順 |
| ＋ 意味の検索（5.6） | 原文を、意味でも検索する | 埋め込み |
| ＋ 背景の知識グラフ（5.8.2） | 共通とその相手の背景から知識を作る。証拠をすべて読める Claim を、原文とは別に引ける | 知識グラフ |

- 拡張は、それぞれ独立に選べる。まとめる手順は、ホストの提案で作った考えも、材料にする。
- 内省は、開始時期によらず未処理の発言を対象にする（5.9）。ホストの提案で処理した発言も、会話の流れや前の会話の発言として渡りうる。
- ホストが直接作る共通の考えには、元の考えも、読んだ候補と参考の記録もない。相手ごとの考えが取って代わられても反対に数えず、忘却や人の操作で相手ごとの考えが消えても、共通の考えは残る。直接結んだ発言の忘却は 5.10 による。

## 3. 状態

次の表では、原文の行を除き、`persona.db` の表を示す（[schema.sql](../../crates/psynive-core/src/schema.sql)）。借りた DB の形では [shared.sql](../../crates/psynive-core/src/shared.sql) も使う。

| もの | 表 | 持つもの |
|---|---|---|
| 人格の出発点 | `persona` | `Seed` の JSON、世代の UUID と状態の版。名前、プロフィール、気質、価値観、価値観の動く幅、普段の話し方、最初から持つ考えを、一度だけ取り込む |
| 相手と会話 | `partner`、`session` | 相手と会話用の Scope の対応、相手ごとの会話と記憶側の会話 ID の対応 |
| 原文 | `memory.db` | 相手の発言、人格の応答、ホストの覚え書き、背景 |
| 出所と忘却の控え | `recorded_input`、`forgotten_input` | 会話の原文の ID、相手、話し手の別（`owner` は `partner` か `persona`）。忘却の控えは ID と後片付け済みの印（`memory_cleaned`）を持つ |
| 痕跡 | `experience_trace` | 相手の発言ごとに 1 つの `Trace`。相手、会話、原文の ID、発言の時刻、重み、処理済みの時刻を持つ |
| 続く考え | `belief` | `Belief` の文、相手、Seed かどうか、変わりうるか、棄てたかどうか、作成時刻。確立や係争は、読むたびに計算する |
| 証拠の台帳 | `belief_trace` | 考えと痕跡の組に、支持か反証か、文の生成元か、結んだ時点で処理済みだったかを記す |
| 取って代わる関係 | `belief_replacement` | 新しい考えの ID と、それが指す古い考えの ID |
| まとめの元と、見せた候補と参考 | `belief_source`、`belief_read` | 経験則の元に選んだ考えと、その回に見せた全候補と参考を、分けて記す |
| 例外の対象 | `belief_exception` | 例外と、その対象の経験則の組。反証から作った例外と、例外と認めた既存の経験則 |
| 価値観の証拠 | `value_trace` | 価値観と痕跡の組に、支持か反証かを記す |
| 提案が読んだ発言 | `belief_read_input`、`belief_trace_read_input`、`value_read_input` | 提案の `read_inputs` を、新しい考えごと、既存の考えや価値観への結びつきごとに持つ。内省では、モデルに渡した会話の発言である |
| 操作の記録 | `evolution_event`、`consolidation_event`、`admin_event` | 提案と忘却、まとめ、人の操作を、版と時刻とともに記す。発言や考えの文は、持たない |
| 手順の進み具合 | `reflection_failure`、`reflection_too_large`、`reflection_input_rejected`、`consolidation_state`、`consolidation_exception`、`consolidation_recognition`、`consolidation_truncation` | 相手ごとの内省の失敗回数と、入力が大きすぎた相手の必要なバイト数、入力拒否の印と、まとめで検討済みの入力、答えた例外の束、例外かを答えた組の控えと、材料ごとの打ち切り回数。これらの更新だけでは、版は進まない |
| 共有時の Scope | `shared_material` | 覚え書きと背景の用途名をホスト側の Scope ID に対応づける。会話の Scope は `partner` に記す |
| 共有時のターン | `shared_turn`、`shared_text_trace` | 発言・応答の組、再送の鍵、本文の状態と読み位置を記す。ビュー `shared_text_trace` は本文が `present` の発言に対応する痕跡だけを返す |
| 共有時のディレクトリ | `shared_turn_directory` | 鍵を指定した組だけ、発言の ID（`utterance_id`）に 32 バイトの鍵（`directory_key`）を結ぶ |
| 埋め込みの実行権 | `vector_lease` | 人格ごとに 1 行。トークン、相手、取得時刻と期限を持つ（5.8.1） |
| 学びの方針 | `learning_direction_override`、`learning_direction_event` | 現在の選択と変更履歴。履歴には方針の本文を残さない |
| 分割内省中の取り消し | `removed_piece_belief`、`removed_piece_value` | 管理者が外した考え・価値観と痕跡の組（5.9） |
| 学びの実行権 | `learning_lease` | 内省とまとめで共用する 1 行。種別、トークン、内省なら相手と会話、取得時刻と期限を持つ（5.9） |
| モデル呼出し | `llm_usage`、`reflection_probe` | 内省とまとめる手順で、実際にモデルを呼んだ回ごとに、種類、相手、提供元とモデルの ID、開始時刻、所要時間、API の成否と失敗理由、人格への適用結果、使用量を記す。許可されなかった回は、記さない |

`Seed` の JSON では `name`、`profile`、`beliefs` が必須である。`revisable_beliefs`、`traits`、`values` の既定は空の配列、`voice` は `null` である。気質は `id`、`label`、`baseline`、任意の `description`（既定は空文字）を持つ。価値観は `id`、`statement`、`priority`、`rigidity`（`hard_boundary`、`core_value`、`preference`）を持つ。

`Seed.learning_direction` は任意の学びの方針で、省略時は `null`。指定する文は上書きと同じく 2,000 Unicode スカラ値以内で、NUL を含まず、空白以外の文字を含む。改行は許す。

`Seed.name` は、人格の応答の話し手である。名前は Unicode スカラ値で 128 字以下とし、空や空白だけの名前は認めない。CR、LF、NUL を含まない。`Seed.profile` は、プロフィールの文である。`Seed.voice` は、普段の話し方を表す JSON である。`Seed.beliefs` と `Seed.revisable_beliefs` の文は、この順に、それぞれ取り込み順で、共通の `Belief` にもなる。どちらの文も、CR と LF を含まない。前者を固定の Seed、後者を変わりうる初期の考えと呼ぶ。`Belief.revisable` は、後者だけが真である。

気質（`SeedTrait`）の `label` と、価値観（`SeedValue`）の `statement` は、空白を除いて空にはできない。各 ID は、相手の ID と同じ文字と長さの規則に従う。気質の中、価値観の中で、それぞれ重複を許さない。

気質の基準値 `baseline` と、価値観の優先度 `priority` は、0〜1 の数である。段階（`LevelLabel`）は、0.2 未満が `VeryLow`、そこから 0.4 未満が `Low`、0.6 未満が `Neutral`、0.8 未満が `High`、残りが `VeryHigh` である。気質の段階は固定である。価値観は、段階にだけ、証拠によるずれがある。

`Seed.value_shift_steps` は、価値観の段階が、証拠で Seed から何段階動くかである（5.5）。0〜2 の整数で、省けば 1 である。

`Seed`、`SeedTrait`、`SeedValue` は、型にない欄を拒む。書き誤った任意の欄が、省いた欄として読まれないためである。`voice` は JSON の読取り時に入れ子も含めて重複キーを拒む。中身の欄と型を制限するのは運用の `create` である（[運用の仕様](../operation/spec.md#212-入力を書く)）。

## 4. 入口

家を扱う `Home` と、人格を扱う 3 つの入口がある。

| 入口 | 受け持つもの | DB |
|---|---|---|
| `Home` | 家の解決、人格のパスと一覧（`PersonaEntry`） | 一覧で Seed を読む。`memory.db` の排他は取らない |
| `Persona` | 1 つの人格のフォルダ。作成、削除、リセット、学び、`Psynive` の操作 | 操作のたびに開いて閉じる |
| `Psynive` | 人格全体を扱う、信頼されたホストの入口 | 開いているあいだ、`memory.db` を排他で持つ |
| `SharedPersona` | ホストの DB を借りる人格。会話の保存と読取り、学び、忘却、片づけ | `persona.db` を開く。記憶の DB はホストが開いたまま持つ |

相手の識別はホストが担い、記憶を引く AI に相手の ID を自由に選ばせない。応答のために読むのは、その相手に渡せる材料に限る。学びや点検では相手をまたぐ材料も扱う。そこで得た材料を応答に使わない。

公開する型は [lib.rs](../../crates/psynive-core/src/lib.rs) にまとめている。`Result<T>` の失敗は `Error` である。`Invalid` は不正な欄、`Memory`、`Sqlite`、`Json`、`Io` は元のエラーを持つ。`is_in_use()` が真なのは `Memory(memnive_core::Error::InUse)` だけで、学びの実行権を取れない `Leased` や確定待ちを打ち切った `CommitInUse` とは区別する。提案や人の操作の却下は、各操作の戻り値で理由を返す。

`ScopeId` と `LexicalFilter` は `memnive-core` から再エクスポートしており、`psynive_core::ScopeId` と `psynive_core::LexicalFilter` として使える。[Error::is_cancelled()](../../crates/psynive-core/src/error.rs) は `Error::Memory(memnive_core::Error::Cancelled)` のときだけ真を返す。提案の却下理由 [Rejection](../../crates/psynive-core/src/proposal.rs) も `std::error::Error` を実装する。

次の公開 enum 18 件は `#[non_exhaustive]` である。SDK の外から `match` するときは、将来の追加に備え `_` の分岐を用意する。

- 操作・履歴・出所は `Error`、`Rejection`、`AdminRejection`、`EventKind`、`Change`、`HistoryEvent`、`MemorySource`、`ScopePurpose`。
- 学びとモデルは `AcquireReflection`、`AcquireConsolidation`、`ConsolidationStatus`、`LeaseOutcome`、`LearnStep`、`ReflectionResult`、`ConsolidationResult`、`ModelCallKind`、`GeneratorProvider`、`LlmUsageStage`。

### 人格のフォルダ

`Persona` と運用の CLI は、家と人格の ID で指す。低い層の `Psynive::open(dir)` はパスを受ける。人格は `<home>/personas/<id>/` に置く。フォルダ名だけが ID である。

- `Home::resolve` は、明示のパス、環境変数 `PSYNIVE_HOME`、利用者のホームの `.psynive` の順で家を決める。選んだ値が空か、利用者のホームが必要なときに求められなければ失敗する。相対パスは、そのときの作業フォルダを基に絶対パスにする。作業フォルダを家の代わりにはしない。
- `Home::dir` は家を、`Home::persona_dir` は ID に対応するフォルダを返す。どちらもフォルダを作らない。`Persona::dir` は人格のフォルダを返す。
- `Home::list` は `personas/` 直下の、ID の形に合う名前だけを昇順で返す。各項目は ID と、Seed の名前か読めない理由を持つ。`memory.db` の排他は取らない。家や `personas/` がなければ、何も作らずに空を返す。

| 用途 | `Persona` の入口 | すること |
|---|---|---|
| 作る | `Persona::create(&home, id, seed, backgrounds, models, cancel)` | 新しい ID で、Seed と背景（`NewBackground`）を取り込み、渡された `models.json` の中身をそのまま置いて、まとめて公開する。中身が JSON のオブジェクトでないか、どの階層でも同じオブジェクト内に重複するキーがあれば、ファイル全体を拒み、作らない。フォルダがあれば、空でも失敗する |
| 開く | `Persona::open(&home, id)` | Seed を読み、`memory.db` があることを確かめる。フォルダも DB も作らず、`memory.db` の排他も取らない |
| 下見 | `Persona::preview(&home, id)` | 削除やリセットの前に、Seed 名（または異常理由）、シンボリックリンクか、有効なリース（内省・まとめを優先し、なければ埋め込み）、`models.json` の有無を読み取り専用で返す。`memory.db` の排他は取らない |
| リセットの下見 | `Persona::preview_reset(&home, id, options)` | `preview` と同じ `PersonaTargetInfo` を返す。シンボリックリンクと Seed の欠損を拒み、背景を残すときだけ `memory.db` の有無と大きさも確かめる |
| 消す | `Persona::delete(&home, id, force)` | 人格のフォルダを完全に消す。シンボリックリンクはリンク自体だけを外し、リンク先は消さない。不完全・破損フォルダも消せる。`DeleteReport` にリンクを外したかを返す。`force` が偽なら、`in_use` と有効なリースを拒む |
| リセット | `Persona::reset(&home, id, options, cancel)` | Seed と `models.json`（あれば）と、既定では背景（`!options.drop_backgrounds`）を残して新しいフォルダに作り直し、入れ替えて `state_version = 0` に戻す。シンボリックリンクは `Error::PersonaSymlink` で拒む。`force` が偽なら `in_use` と有効なリースを拒む（背景を残す場合は `force` でも `memory.db` の排他取得が要る）。背景の独自 `dedupe_key` は引き継がれない。`ResetOptions` で指定し、残した背景の件数を `ResetReport` に返す |
| 操作 | `operate` | 呼ぶたびに 2 つの DB を開いて `Psynive` を渡し、返ると閉じる |
| 学び | `learner` | フォルダの `models.json` から、選んだ処理（`Learning`）の設定を読み、有効なら `persona.db` の世代を同じフォルダロックの下で取得して `Learner` を返す |

- `reset` の退避先 `.resetting-<id>-<uuid>` があり、ロックを取れなければ再試行を促す。ロック取得後に本体がなければ、退避先を示して停止する。本体があれば利用を続けられる。退避先は自動では消さない（[復旧手順](../operation/spec.md#28-人格の削除とリセット)）。
- `force` が偽の `delete` と `reset` は、内省・まとめ・埋め込みのリースに加え、`memory.db` の排他を取って共通・全相手の背景の知識抽出リースも調べる。有効なものがあれば `Error::Leased` を返す。背景を消す場合も同じである。
- `create` は、`<home>/personas/` の中の仮のフォルダに背景と Seed をこの順に取り込み、2 つの DB を閉じてから、名前を変えて公開する。失敗と取消しでは、その ID で公開しない。残った仮のフォルダは ID の形に合わないので、Seed があっても一覧に出ず、ID でも開けない。Unix では、家、`personas/`、仮のフォルダを 0700 で作る。既にあるフォルダの権限は変えない。
- `operate` で 2 つの DB を開く間は `personas/.<id>.lock` の共有ロックを取る。`create` の公開、`delete` の退避、`reset` の入れ替えには排他ロックを取る。ロックファイルは人格の削除後も残り、`Home::list` には出ない。また、既存の人格を開く経路は欠けたフォルダや DB を自動作成しない。
- 人格のフォルダがなければ `PersonaMissing` を返す。フォルダがあっても、`Persona::open` は `persona.db` か Seed がなければ、`operate` は `persona.db` がなければ、何も作らずに `SeedMissing` を返す。打ち間違えた ID で、新しい人格を作らないためである。`Psynive::open` は、なければ作る。
- `Persona::open`、`Home::list` が使う `read_seed` は、既存の `persona.db` を読み書き可能な形（`SQLITE_OPEN_READ_WRITE`）で開き、すぐに `PRAGMA query_only = ON` を設定する。これにより、強制終了で残ったロールバックジャーナルから SQLite が最初の読み出し時に復旧できる。一覧を読むだけの `Home::list`（`psynive-ops ls`）でも、この復旧で DB に書き込むことがある。開くときに `SQLITE_CANTOPEN` または `SQLITE_READONLY` になれば、読み取り専用で開き直す。復旧には書き込み権限が要る。
- `Persona::open` と `operate` は、`memory.db` が中身のあるファイルでなければ（ないか、空か、フォルダなど）、作らずに `MemoryMissing` を返す。両方がなければ `SeedMissing` が先である。作り直すと、`persona.db` の痕跡が指す原文のない記憶で、会話と学びが続き、欠けに気づけない。あとで元の `memory.db` を戻すと、その間の会話が失われる。
- `learner` は、ファイルか節がないとき、節が `null` か `enabled` が偽のときは、キーを引かずに `None` を返す。ファイル全体の書式とキーの重複は先に調べる（5.8.1）。キーは、ホストが渡す関数で引く。`Learner::step` は 1 回分を進める。内省・まとめ（5.9）と背景の知識抽出（5.8.2）の生成中も、Vector の学習（5.8.1）で保存用の埋め込みを呼び出す間も、両 DB を閉じる。仕事がなければ `LearnStep::Idle` を返す。知識では、`vector` の節も読み、背景の埋め込みを組む。その節が未設定か無効か、背景を許していなければ、埋め込みなしで進む。組み立てに失敗すれば、その失敗を `warning` に持つ。どちらでも、Entity の同一性の判断を省く（5.8.2）。

### ホストの役割

ホストは、相手と会話の ID を指定し、忘却の確認中は保存を止める。単体では `Psynive` で発言と応答を個別に保存する。ホストの DB を借りる場合は `SharedPersona::commit_turn` か `SharedPersona::commit_turn_with_directory` に 2 つの `TurnMessage` を渡す。

材料を文にするのは、アダプタである。`fence` は、本文の中で最も長く続く backtick より長い（3 つ以上の）フェンスを返す。発言をこれで囲めば、本文が見出しを偽れない。

### `Psynive` の入口

`Psynive` の入口は、用途で 3 つに分ける。

#### 相手との会話と記憶

| 用途 | `Psynive` の入口 | すること |
|---|---|---|
| 相手の発言 | `record_utterance` | `UtteranceInput` の原文を保存し、対応する `Trace` を返す |
| 人格の応答 | `record_turn` | `TurnInput` の原文を保存し、`InputId` を返す。痕跡は作らない |
| 応答の材料 | `prepare_turn_context` | 相手、会話、問い、任意の文字予算と類似度の下限、任意の `Embedding` を受け、`TurnContext` を返す |
| 応答の材料 | `prepare_turn_context_with_selection` | `prepare_turn_context` に、前の会話から原文を選ぶ `select` も渡せる。`TurnContext` と `select` の出力を返す（5.6） |
| 相手の ID の検査 | `Psynive::validate_partner_id` | DB を開かずに、ID が英小文字・数字・`_`・`-` の 1〜40 文字かを調べる。登録の有無は問わない |
| 相手の一覧 | `Psynive::list_partners` | `persona.db` の登録と `memory.db` の `partner-X`、`notes-X`、`background-X` から相手の ID を集め、重複を除いて昇順で返す。共通の背景や内部用の Scope は除く。会話のない相手も含み、相手・会話・Scope を新たに作らない |
| 会話の有無 | `session_exists` | 相手と会話の ID の会話が保存されているかを、相手と会話を登録せずに返す |
| 記憶を引く | `search_memories`、`find_memories`、`memory_context` | 一致の順、新しい順、指定した原文の前後を、全文で返す（5.6.1） |
| 覚え書き | `record_note`、`list_notes` | その相手の覚え書きを追記し、`InputId` を返す。残っている覚え書きを保存順に一覧する |
| 忘却の候補 | `find_forget_candidates` | 相手の会話と覚え書きから、語と期間で原文を探す |
| 覚え書きの一括登録 | `record_notes` | 保存順と重複防止キーを指定して取り込む |
| 原文の書き出し | `export_notes`、`export_backgrounds` | 忘却していない覚え書き、背景を範囲ごとの保存順で返す |
| 忘却 | `forget_preview`、`forget_execute`、`forget_execute_checked` | 相手と原文の ID を指定し、影響を調べる。人格側の記録と原文を削除する。下見と一致するときだけ実行することもできる |
| 忘却の後片付け | `finish_forgetting`、`finish_all_forgetting` | 忘却済みの原文を、その相手の会話と覚え書きから、またはその人格のすべての Scope から消し、消した件数を返す |

#### 経験から人格を変える

| 用途 | `Psynive` の入口 | すること |
|---|---|---|
| 提案の適用 | `apply_proposal` | ホストが組んだ `Proposal` を、検査して適用する |
| 内省の材料 | `prepare_reflection` | 指定の相手の内省の入力を、モデルを呼ばずに上限まで縮めて返す。返答から `Proposal` を作れる（5.9） |
| 内省 | `run_reflection_step` | 1 つの会話から、モデルに提案させ、検査して適用する |
| 経験則の材料 | `prepare_consolidation`、`apply_consolidation_reply` | まとめる手順と同じ入力を、モデルを呼ばずに返す。ホストのモデルの返答を、同じ規則で適用する |
| 経験則 | `run_consolidation_step` | 相手ごとの考えを、人格自身の経験則にまとめる |
| まとめの待機確認 | `consolidation_status(input_limit_bytes, cancel)` | DB に書き込まず、実行権の有無と入力の状態を `ConsolidationStatus` で返す（5.9） |
| 実行権の取得 | `acquire_reflection_lease`、`acquire_consolidation_lease` | 入力上限、貸出し期間、`Cancel` を渡し、`AcquireReflection` または `AcquireConsolidation` を返す（5.9） |
| 生成後の確定 | `commit_reflection_attempt`、`commit_consolidation_attempt` | 内省・確認の `ReflectionAttempt` またはまとめの `ConsolidationAttempt` を借りて確定する（5.9） |
| 学びの実行権の確認 | `has_active_learning_lease` | 内省・まとめの有効なリースを調べる（5.9） |
| 手動の確定 | `commit_reflection_lease`、`commit_consolidation_lease` | リースと手動の `LeaseOutcome` を借り、モデル ID を指定して確定する（5.9） |

#### 人格の作成と運用

| 用途 | `Psynive` の入口 | すること |
|---|---|---|
| 開く | `Psynive::open` | フォルダと 2 つの DB を、なければ作って開く |
| 取り込む | `import_seed`、`seed` | Seed を取り込む。同じものの再送は通す。異なるものは `SeedMismatch`、取り込み前の読取りは `SeedMissing` である |
| 新しい人格のひな形 | `seed_template(cancel)` | 取り込んだ当初の Seed と現在の共通の背景を `SeedTemplate`（`seed`、`backgrounds`）で返す。`Persona::create` に渡して新しい人格を作れる |
| 入力の目安 | `Psynive::seed_fit` | Seed を検証し、会話、相手の考え、まとめの候補を含まない内省とまとめの入力のバイト数を `SeedFit`（`reflection_bytes`、`consolidation_bytes`）で返す。上限と照らすのはホストである |
| 背景 | `record_background`、`record_backgrounds`、`forget_background` | 共通か、その相手の背景を追記し、`InputId` を返す。まとめて追記するときは相手の ID をすべて確かめてから保存し、文と時刻から作った重複防止のキーを渡す。同じ範囲に同じ文と時刻の背景があれば、その ID を返す。指定の背景を、記憶の側だけで削除する |
| 背景のファイル | `BackgroundsJson::parse` | 背景の JSON（運用の仕様 2.1.2 の形）を検査し、入力の要素の数（`input_count`）と、同じ範囲・文・時刻をまとめたあとの背景（`backgrounds`）を返す。人格を開かず、何も保存しない。誤りは、0 から数えた位置（`background[3]` の形）と理由で返し、`text` の値は含めない（知らない欄の名前は理由に出る）。`psynive-ops` とホストが同じ検査を使う |
| 背景の知識 | `run_knowledge_step`、`search_knowledge` | 背景から知識グラフを作る。証拠を読める Claim を検索する |
| Vector | `run_vector_step` | 許した会話、背景と背景由来の知識を、1 回分だけ埋め込む。埋め込みの前に忘却の後片付けをする（5.10）。`VectorReport` に作業がなかったか、呼出し回数、保存件数、失敗の印を付けた件数、呼出し全体の失敗があればその理由を返す |
| 内省の運用 | `reflection_status`、`clear_reflection_failures` | 未処理の総数と、相手別の失敗回数、必要なバイト数、入力拒否の印、有効なリースを読む。指定した相手の失敗回数、必要なバイト数と印を消す |
| モデル呼出し | `list_model_calls` | 内省とまとめる手順の呼出しの記録（3）を古い順で返す |
| 使用量の集計 | `llm_usage`、`llm_usage_by_interval` | 開始時刻が指定期間または各区間に入る呼出しを集計する（5.9） |
| モデル呼出しの件数 | `count_model_calls_since` | 指定した時刻を含め、それ以降の呼出しを数える。時計が戻って現在より先になった記録も含む |
| 人の操作 | `preview_admin_change`、`apply_admin_change` | 考えの削除、支持・反証 1 件の取り消し、取って代わる関係の解除、例外の対応の解除、価値観の証拠の 1 件・一括削除について、影響と版を調べる。版を照合して適用する |
| 考え | `list_beliefs` | 共通と指定の相手の考えを、棄てたものも含め、Seed を先頭に ID 順で返す |
| 証拠と元 | `list_belief_traces`、`belief_sources`、`belief_exception_of` | 指定の考えに直接結んだ `BeliefTrace`（痕跡の ID、向き、生成元か）を、相手をまたいで発言順に返す。まとめの元の ID は ID 順で、保存した例外の対象は状態によらず `Option<BeliefId>` で返す |
| 価値観 | `list_values`、`list_value_traces` | `ValueState` を Seed の並びで返す。指定の価値観に直接結んだ `ValueTrace`（痕跡の ID と向き）を、相手をまたいで発言順に返す。Seed にない ID には何も返さない |
| 版と履歴 | `state_version`、`list_evolution_events`、`list_consolidation_events`、`list_admin_events` | 現在の版を読む。提案と忘却は `EvolutionEvent`（`EventKind::Proposal` と `EventKind::Forget`）、まとめと例外認定は `ConsolidationEvent`（変更ごとに `ConsolidationChange`）、人の操作は `AdminEvent` として、それぞれ版の順で読む |
| 履歴の件数 | `evolution_event_count` | 提案の適用と忘却の記録を合わせて数える |
| 痕跡 | `list_traces` | 相手の痕跡を、発言時刻、同時刻なら痕跡の ID の順で返す |

相手の発言と人格の応答は、どちらからでも、その相手と会話を登録できる。記憶側に原文を保存してから、人格側に出所を記す。`dedupe_key` を渡すと、同じ Scope に同じキーと内容が残っている間は、同じ原文の ID を得る。内容の不一致は、競合になる。同じ ID に、痕跡を重ねて作らない。

状態の版は、Seed の取り込み時に 0 である。発言、応答、覚え書き、背景の保存と、背景の削除では進まない。提案の適用、経験則の作成、既存の経験則の例外認定、人格側に削除か新しい控えを伴う忘却、学びの方針の変更、人の操作の適用で、1 回につき 1 進む。借りた DB の形では、片づけで仮説を手放したときにも進む。

**学びの方針。** 単体・共有の `effective_learning_direction` は、実効の文、出所、改訂番号 `revision`、更新時刻と人格の `state_version` を返す。`set_learning_direction` は文を上書きし、`clear_learning_direction` は Seed の指定も無効にし、`reset_learning_direction` は Seed に戻す。内省・まとめの有効なリースがあれば拒み、人格の版を照合する。同じ選択と文なら変更しない。選択が変われば文が同じでも変更とし、人格の版と改訂番号を各 1 進め、通常のまとめの打ち切り回数だけを消す。検討済みの材料は開き直さない。

`list_learning_direction_events` は版、時刻、操作、改訂番号を返す。共有では `list_history` にも含む。`evolution_event_count` には含めない。実効の文は応答用の文脈と通常のまとめに渡す。内省・例外の作成・例外認定には渡さない。

**別の人格への引継ぎ（fork）。** 単体・共有とも `export_notes` は相手の覚え書きを、`export_backgrounds` は共通、指定した相手の順で背景を返す。各範囲では保存順で、重複や時刻の欠落も保つ。`record_notes` は `NewNote` の並びを順に保存し、同じキー・本文・時刻の再試行には残っている ID を返す。途中で失敗すると先頭の一部だけが残りうる。

ページ間や複数の入口にまたがるスナップショットはない。ホストは元の人格の書込み・忘却・学びを抽出の間は止め、取り込み先も完了まで公開せず、再試行中の別の書込みと忘却を止める。`has_active_learning_lease` が偽でも後続の取得や回収前の確定は防げない。`state_version` だけでは原文の保存や背景の削除も検出できない。

### 借りた DB で動く人格

`SharedPersona` は、ホストが開いている `memnive-core` の DB を借りて、1 つの人格を動かす入口である（[Core の設計判断](decisions.md)の 1）。

- **開く。** `SharedPersona::open(dir, memory)` は、`dir` の `persona.db` だけを開き、なければ作る。`memory` は、ホストが開いた DB（`Arc<Core>`）である。`memory.db` は開かず、作らない。DB のプロセス間の排他は、ホストが持つ。新しい人格は、開いたあとに `import_seed` で Seed を取り込む。違う Seed をもう一度取り込むと、拒む。`persona.db` に記した Scope が、渡された DB に 1 つでもないときは、開かずに `UnknownScope` を返す。新しい Scope を作る前にも、同じことを確かめる。別の DB を渡されて、1 つの `persona.db` が 2 つの DB を指すのを防ぐ。まだ Scope を記していない人格では、DB の違いは分からない。1 つの人格のフォルダを 1 つの DB とだけ組にするのは、ホストの受け持ちである。開くと、SDK の環境（名前は `psynive-core`）を、その DB に登録する。環境 ID は単体と共通で、公開定数 `psynive_core::ENVIRONMENT`（`memnive_core::EnvironmentId`）から取得できる。
- **Scope。** 会話、覚え書き、背景の分け方は、単体と同じである。Scope は、要るときに SDK が作る。名前は、`psynive-` に乱数の ID（32 桁の小文字の 16 進）を付けた 40 字で、人格や相手の ID を含まない。どの Scope がこの人格のものかは、`persona.db` に記した Scope の ID だけで決める。名前が合っていても、記していない Scope は、この人格のものとして扱わない。
- **ほかの Scope に触れない。** 同じ DB にある、ホストの Scope とほかの人格の Scope は、読まず、相手として数えず、検索せず、忘却の後片付けでも消さない。
- **ホストに知らせること。** `scope_bindings` は、この人格の Scope の ID と用途（`ScopePurpose`: 会話とその相手、覚え書きとその相手、背景と共通か相手か）を返す。ホストは、Scope の作成や書込みのあとにこれを読み、自分の設定に対応を持つ。SDK が作る Scope の名前の形は、`is_shared_scope_name` で見分ける。この形の名前は、対応のないものも含めて、ほかの用途に使わない。
- **使用量。** `SharedPersona` でも `llm_usage` と `llm_usage_by_interval` を使える。`SharedPersona::inspect_llm_usage` と `SharedPersona::inspect_llm_usage_by_interval` は、ホストの DB を開かずに、既存の `persona.db` を読み取り専用で集計する。版が 0 でユーザーの表がなければ空の一覧を返す。いずれも原文の片づけを再開しない。
- **読取り権限の確認。** `SharedPersona::inspect_access(dir, partner, include_direction, cancel)` は、ホストの DB を開かず、既存の `persona.db` から Seed、全 Scope の対応、人格全体の忘却の後片付けと指定した相手の原文の片づけが残っているかを、読み取り専用の 1 トランザクションで返す。`include_direction` が真なら、現在の学びの方向も返す。Seed が未取り込みなら `Error::SeedMissing` を返す。`has_pending_release` は指定した相手だけを対象とする。ほかの相手の片づけが残っていれば、`SharedPersona::open` で復旧が始まったり、`Error::Leased` が返ったりすることがある。WAL の読取り時に SQLite が `persona.db-shm` の読取り位置を更新することがあるが、`persona.db`、既存の `persona.db-wal` の内容、人格の状態は変えない。
- **復旧時の操作。** ホストの DB を閉じたまま、既存の `persona.db` を移行せずに使える。[SharedPersona::inspect_seed(dir)](../../crates/psynive-core/src/shared/inspect.rs) は `persona.db` を読み取り専用で開き、取り込んだ Seed を返す。未取り込みなら `Error::SeedMissing` を返す。`SharedPersona::inspect_scope_bindings(dir)` は登録済みの Scope と用途を読み取り専用で返す。版が 0 でユーザーテーブルがなければ空の一覧を返し、Scope ID の重複は拒む。`SharedPersona::abort_learning_lease(dir, &token)` は、内省・まとめのリースから `token()` で取得したトークンに一致するリースだけを解放し、解放できたときに `true` を返す。
- **版。** 借りた DB の形の `persona.db` の `user_version` は `0x50530005` である。新規作成を除き、この版だけを開く。この版で `shared_turn_directory` がなければ、書込みのできる形で開くときに、版を変えずに表と索引を作る。版が違えば移行せずに `Error::UnsupportedSchema` を返す。単体の入口は、借りた DB の人格の `persona.db` を開かない。逆も同じである。原文の ID が、別の DB を指しているためである。単体の `Persona::delete` と `Persona::reset` も、下見と実行のどちらでも、借りた DB の人格を拒む（`Error::UnsupportedSchema`）。`force` でも拒む。ホストの DB に原文を残したまま、Scope の対応と忘却の控えを失うためである。

| 用途 | 入口 | 動作 |
|---|---|---|
| 覚え書き・背景 | `record_notes`、`export_notes`、`export_backgrounds`、`forget_background` | 中断した本文削除を復旧し、単体と同じ範囲と順序で扱う |
| 実行権の確認 | `has_active_learning_lease` | 本文削除を再開せずに内省・まとめのリースを調べる |
| 新しい人格のひな形 | `SharedPersona::seed_template(cancel)` | 中断した本文削除を復旧し、元の Seed と現在の共通の背景を `SeedTemplate` で返す。背景のページ間で同じスナップショットを保証しないため、取得中の書込みはホストが止める |
| 応答の材料 | `prepare_turn_context`、`prepare_turn_context_with_selection` | 単体と同じ規則で材料を返す。ただし、指定の会話の原文は入れない（下の「応答の材料」）。埋め込みは使わず、背景も会話も語の一致だけで探す |
| ターンの保存 | `commit_turn(partner, session, utterance, reply, delivery, cancel)` | 発言と応答を 1 組で保存し、痕跡を記す。発言、応答の順に 2 つの `InputId` を返す。人格の文脈を渡せたとホストが確かめたときは `ContextDelivery::Supplied`、渡せなかったときや分からないときは `ContextDelivery::NotSupplied` を渡す |
| ディレクトリを添えて保存 | `commit_turn_with_directory(partner, session, utterance, reply, delivery, directory_key, cancel)` | `directory_key: Option<[u8; 32]>` を受け取る。`None` は `commit_turn` と同じ。返す ID と再送の規則も同じ |
| 内省 | `acquire_reflection_lease`、`commit_reflection_attempt` | 実行権を取って材料を作り、生成と確認の結果をまとめて確定する（5.9） |
| まとめの待機確認 | `consolidation_status(input_limit_bytes, cancel)` | DB に書き込まず、実行権の有無と入力の状態を `ConsolidationStatus` で返す（5.9） |
| まとめる手順 | `acquire_consolidation_lease`、`commit_consolidation_attempt`、`commit_consolidation_lease` | 実行権を取得し、生成した試行または手動の結果を確定する（5.4、5.9） |
| 内省の様子と再開 | `reflection_status`、`clear_reflection_failures` | 実行権、未処理数、止まった理由を読む。指定の相手の失敗回数、必要なバイト数、入力拒否の印を消す |
| 片づけ | `release_turn_text(partner, learning_enabled, cancel)` | その相手の仮説のうち、期限に達したものを手放す。残す組を SDK が決め、ほかの組の発言と応答の原文を消す。今回新たに片づけた組の数（`usize`）を返す |
| ターンの照会 | `turn_inputs(partner, utterance_key)`、`turn_of_input(partner, input)` | 相手と、発言の鍵か、発言と応答のどちらかの `InputId` から、保存の済んだ組の 2 つの `InputId` を返す。本文を消したあとも、忘却のあとも返す。該当する組がなければ `None` を返す |
| 覚え書きの準備 | `ensure_notes_scope(partner, cancel)` | 相手の覚え書きの Scope がなければ作り、その ID を返す。最初の覚え書きの前から `scope_bindings` に出る |
| 覚え書きの保存 | `record_note(partner, text, occurred_at, cancel)` | 保存順で、その相手の忘却していない直前の覚え書きと本文が同じなら、書き込まずにその ID を返す。時刻は変えない。同じ文を 2 回、取り下げ、もう一度同じ文の順に渡すと、3 件が残る |
| 背景の保存 | `record_background`、`record_backgrounds` | 単体と同じ。まとめて保存するときも、時刻と文から同じ重複防止のキーを作るので、途中で止まった保存を同じ入力でやり直すと、保存済みの背景は元の `InputId` を返す |
| 背景を探す | `search_backgrounds(input, embedding, cancel)` | 共通の背景とその相手の背景から、問いに合う背景を最大 5 件と、問いの埋め込みの結果（`SemanticSearch`）を返す（下の「背景を意味でも探す」） |
| 記憶を引く | `search_memories(input, cancel)`、`find_memories`、`memory_context` | この人格の Scope から読む（5.6.1）。`SharedPersona::search_memories` は埋め込み引数を持たず、語の一致だけで探す |
| 原文を 1 件読む | `get_memory(partner, input_id, cancel)` | `find_memories` と同じ範囲から、指定の相手の発言・応答・覚え書き・背景または共通の背景を `MemoryItem` で返す。該当なし、忘却済み、本文の片づけ済み、ほかの相手や人格だけに見える原文は `None` を返す |
| 考えと価値観 | `list_beliefs(partner)`、`list_values()` | 単体と同じ。共通と指定の相手の考えを、Seed と棄却済みも含め、状態、支持・反証の集計、置き換えた元の ID とともに返す。価値観は Seed の段階と現在の段階を返す |
| 人の操作 | `SharedPersona::preview_admin_change(change, cancel)`、`SharedPersona::apply_admin_change(change, base_version, cancel)` | 人格全体を対象に影響を下見し、版を照合して適用する。ホストはどちらの呼出しでも管理権限を確認する（5.11） |
| 変化の履歴 | `list_history(partner, before_version)` | 指定の相手の提案と忘却（`EvolutionEvent`）、人格共通のまとめ（`ConsolidationEvent`）、人の操作（`AdminEvent`）と方針変更（`LearningDirectionEvent`）を版の降順に最大 20 件、`HistoryPage` で返す。最初は `None`、続きは `next_before_version` を渡し、その版を含めずに読む |
| 考えの根拠 | `list_belief_evidence(partner, belief_id, cursor, cancel)` | 指定の考えと、棄却していないまとめの元に結んだ、指定の相手の本文が読める発言を `BeliefEvidencePage.items` に最大 20 件返す。発言時刻の古い順、同時刻なら痕跡 ID の昇順。発言ごとに 1 件の `BeliefEvidenceItem` に全リンク（考えの ID、支持・反証、痕跡の ID）、会話の ID、発言、残っていれば応答をまとめる。最初は `None`、続きは `next_cursor` をそのまま渡す。別の人格・相手・考えのカーソルは `Error::Invalid("cursor")` で拒む |
| 会話の一覧 | `list_conversations(partner, cursor, cancel)` | 指定の相手の発言と応答を組にし、最大 20 組をページ内で会話ごとにまとめて `ConversationPage` で返す。最初は `None`、続きは同じ人格と相手で `next_cursor` を渡す |
| 忘却 | `forget_preview`、`forget_execute_checked` | 影響を調べ、下見と一致するときだけ消す |
| 忘却の後片付け | `finish_forgetting`、`finish_all_forgetting` | 忘却済みの原文を、その相手の Scope から、またはこの人格のすべての Scope から消す |
| 読む | `seed`、`list_partners`、`list_traces` | 単体と同じ。相手の一覧は、この人格の Scope と登録だけから集める |

- **中断した本文削除の復旧。** [SharedPersona::ready](../../crates/psynive-core/src/shared.rs) は [finish_releases](../../crates/psynive-core/src/shared/release.rs) で削除を完了させる。`open`、`seed`、`seed_template`、`search_backgrounds`、`search_memories`、`reflection_status` などでは、読取りに先立ってこの復旧が走り、DB に書き込むことがある。
  - `consolidation_status`、`llm_usage`、`llm_usage_by_interval` は本文削除を再開しない。
  - ホストの DB が不要な `inspect_access`、`inspect_seed`、`inspect_scope_bindings`、`inspect_llm_usage`、`inspect_llm_usage_by_interval`、`abort_learning_lease` も再開しない。このうち `abort_learning_lease` だけは一致するリースを削除する。
- **続きの読み方。** `list_belief_evidence` と `list_conversations` のカーソルは各 1,024 バイトまで。[decode_cursor](../../crates/psynive-core/src/shared/read.rs) は所定の JSON オブジェクトだけを読み、配列、未知・重複・欠落した欄、型の不一致、上限超過を `Error::Invalid("cursor")` で拒む。どちらも相手の Scope を照合する。根拠では指定した考えとの一致と考え・痕跡の ID が正であること、会話では `0 < turn_id <= max_turn_id` も確かめる。
- **応答の材料。** ホストが今の会話を持っているので、指定の会話の発言と応答は、`recent`、`memories`、`said` のどれにも入れない。`recent` はいつも空である。検索の 5 件と、考えに添える 3 件は、外したあとから選ぶ。その会話から生まれた考えの文は返す。指定の会話が未登録でも、登録しない。
  - `prepare_turn_context_with_selection` では、ホストの関数が、人物像、固定の考え、覚え書き、背景、前の会話の候補を見て、`SharedTurnSelection` を 1 回返す。中身は、残す前の会話（`earlier`）、変わりうる考えに使える量（`belief_budget`）、考え 1 件の長さを添える発言も含めて数える関数（`belief_len`）である。どの考えから残すか、例外と経験則を一緒に残すかは、5.6 の文字予算と同じである。固定の Seed の考えは、いつも残し、この量から引かない。長さを聞くときの考えには、効いている例外の関係を付けて渡す。選んだあとで経験則が落ちれば、返す材料ではその関係を外す。この入口では `TurnContextInput.belief_budget` を使わず、指定があれば `Error::Invalid("belief_budget")` を返す。
- **文脈の受け渡し。** `ConversationTurn` と `BeliefEvidenceItem` の `context_delivery` は、応答のためにホストが人格の文脈を渡せたときは `ContextDelivery::Supplied`、渡せなかったときや確認できなかったときは `ContextDelivery::NotSupplied`。応答の本文が残っていない根拠にも保存時の印を返す。
- **`list_conversations`** は借りた DB の形で、発言と応答の両方の本文が読める組だけを、終了時刻の新しい順、同時刻なら後に保存した順で選ぶ。保存の途中、片づけ済み、片方でも忘却済みの組は出さない。会話はページ内で最初の組が出た順に並び、複数のページにまたがる会話は `session_id` でつなげられる。続きでは最初のページのあとに保存した組を除き、いま読めるかを照合し直す。
- **ターンの記録。** 借りた DB の形だけが、`persona.db` の `shared_turn` に、保存の済んだターンを 1 組 1 行で持つ。本文がなくても組をたどれるように、相手、発言と応答の原文の ID、ホストの鍵 2 つ、終了時刻、文脈を渡せたかの印、本文の状態（`present`、`releasing`、`released`）を記す。分けて読む発言には、どこまで読んだかをバイト数（`read_bytes`、初めは 0）で持つ。終了時刻は応答の元の時刻で、同時刻なら表に書いた順とする。出所と痕跡と同じトランザクションで記し、呼び直しても最初の印を変えない。
- **ディレクトリの鍵。** ホストが同じディレクトリを見分けるために渡す。SDK は鍵の中身を解釈せず、応答の材料を選ぶときに一致だけを見る（5.6）。組と同じトランザクションで記し、鍵がない場合も含めて初回の保存で決める。再送では追加も変更もしない。発言か応答のどちらかを忘却したときと、本文の片づけを終えて `released` にするときに、その組の鍵を消す。
- **学び。** ホストは実行権を取り、人格を閉じたまま別のスレッドでモデルを呼び、同じ人格を開き直して結果を確定できる。まとめの結果も借りて確定し、エラーのときは同じ結果でやり直せる。呼出し中も保存と忘却を受け付ける。保存だけでは版は進まない。忘却で版が進むと、忘却前の材料から作った提案は確定のときに `StaleVersion` で却下する。
- **期限で手放す仮説。** `release_turn_text` は、本文を残す組を決める前に、その相手に限った仮説と、内省が棄てた仮説（`Archived`）を調べる。その相手の内省済みの発言のうちいちばん新しいものが、最後に支持を結んだ発言より 90 日以上あとなら、仮説を消す。どちらも発言時刻で比べる。途中まで読んだ発言を最新の内省済みの発言には数えない。内省を待つ発言や、時間の経過だけでは期限は進まない。
  - Seed、共通の考え、確立した考えは消さない。まとめの元（`belief_source`）と、まとめるときに読んだ考え（`belief_read`）も残す。
  - 仮説と一緒に、証拠の結びつき、読んだ発言の記録、取って代わる関係を消す。1 件以上消せば、件数によらず版を 1 つ進める。その仮説だけの証拠だった組は、同じ回から次の規則で片づける。
- **本文を残す組。** 相手ごとに、会話をまたいで、忘却していない組のうち保存順で新しい 20 組を残す。これに加えて、発言を考え（仮説を含む）か価値観の証拠に結んだ組は、支持でも反証でも残す。内省が窓や `earlier` で読んだだけでは残さない。
  - `learning_enabled` は、呼ぶたびにホストが渡す。真なら、途中まで読んだ組も含めて内省を待つ組をすべて残し、待つ組がある間は内省済みの新しい 20 組も残す。失敗などで内省が止まっていても同じである。偽なら、内省を待たずに片づける。
  - 発言か応答の片方だけを忘却したターンは、どちらの 20 組にも数えない。残った原文は、新しい組が 20 組そろって範囲を外れたら片づける。残った発言が証拠に結ばれているか、内省を待っているときは、上と同じ規則で残す。
  - 本文の片づけだけでは版は進まない。出所、痕跡、残った考えや価値観についての読取りの記録と証拠の結びつき、ターンの行、内省の失敗の記録は残す。内省の処理済みの印を付けず、学びの履歴も増やさない。
- **片づけの中断。** 先にこの人格の途中の忘却を終える。学びのリースが有効なら `Error::Leased` を返す。期限の切れたリースは回収する。`persona.db` で仮説の削除と版の更新、対象の組に `releasing` を記す処理を 1 トランザクションで確定し、借りた DB から両方の原文を消してから `released` にする。途中で止まったら、次に開くとき、または同じハンドルで復旧を伴う操作をするときに、読取りや学びに先立って削除と状態の更新を終える。`consolidation_status` は片づけを再開せず、考えと証拠だけで待機状態を調べる。再開した分は新たに片づけた数に含めない。
- **ターンの鍵。** 発言と応答には、空でない別々の `dedupe_key` が要る。欠けているか空なら `Error::Invalid("dedupe_key")` を返す。鍵は相手ごとに発言と応答で共用し、原文が消えてもほかのターンには使えない。鍵は忘却のあとも `persona.db` に残るため、発言や応答の内容を含まない不透明な識別子を使う。
  - 同じ組を呼び直すと、本文があるときは元の内容や時刻との一致を確かめる。本文を消した組は、発言と応答の鍵がそれぞれ一致すれば、書き込まずに元の ID を返す。片方でも忘却した組は `Error::Forgotten` を返す。
  - 鍵が片方だけ合う、発言と応答が逆である、別々の組の鍵を合わせる、本文があるのに内容が違うなどの衝突には `Error::Memory(memnive_core::Error::Conflict)` を返す。
- **ホストが受け持つこと。**
  - 同じ人格への操作を、1 つずつ順に呼ぶ。
  - 保存の待ちを、止まっても残る形で持ち、同じ鍵と元の時刻で呼び直す。原文を保存したあと、出所を記す前に止まると、出所の決まっていない原文が Scope に残る。SDK の読取りはこれを渡さないが、ホストが Scope を直接読むと見える。呼び直しが終わるまで、その人格の Scope を読ませない。
  - 忘却の確認と、確認の途中の保存の停止を持つ。忘却の前に保存の待ちを片づけ、古い待ちをあとから呼び直さない。保存の済んでいない組には、まだターンの記録がない。
  - DB を前の時点に戻すときは、`persona.db` も 1 組で戻す。
  - 環境を登録するたびに自分の控えを作り直すホストは、人格を開いたあとにも作り直す。
  - ハンドルを捨てれば、SDK は DB への参照を持たない。
- **背景を意味でも探す。** 借りた DB の形では、SDK は Vector を作らない。ホストが、`scope_bindings` の返す背景の Scope（`ScopePurpose::Background`）に対して、自分の巡回で Vector を作る。会話と覚え書きの Scope は対象にしない。`SearchBackgroundsInput.lexical_filter` で、応答用の文脈と同じように一致を絞れる（5.6）。`search_backgrounds` は、背景を許した `Embedding`（`materials.background`）を受け取ったときだけ、語の一致に意味の一致を足す。渡さなければ語の一致だけで探す。近さの下限は、入力、`Embedding`、`memnive-core` の既定の順に決める。問いの Vector をホストのメモリ上のキャッシュに置くかどうかは、入力の `query_vector_cache` で選び、既定では置かない。問いの埋め込みが失敗したとき（時間切れを含む）は、語の一致の結果を返し、`semantic` に失敗を返す。`Cancel` が立つと、検索の全体を `Cancelled` で止める。問いが空白だけのときと、背景の Scope がないときは、何も返さず、埋め込みも呼ばない。検索自体は相手・会話を登録せず、検索結果も保存しない。ただし、中断した本文削除があれば、検索に先立って `finish_releases` で復旧する。応答の材料（`prepare_turn_context`）とは別の呼出しなので、ホストは、語の一致で材料を得たあとに、残りの時間で意味の一致を足せる。
- **ないもの。** 背景の知識グラフ、会話と覚え書きの埋め込み、SDK による Vector の作成、人格のフォルダの作成・削除・リセットは、借りた DB の形にはない。単体で育てた人格を移す入口もない。
- **内省の入力が大きすぎるとき。** 発言を分けても 1 片に必要な大きさを取れなければ（5.9）、その相手の内省を止める。その入力に使った本文を片づけても、必要なバイト数の控えは残る。同じ上限でその相手の内省を再開するには、ホストが内省の失敗の記録を消す必要がある。
- **残りうるもの。** Scope を作った直後、`persona.db` に記す前に止まると、空の予約名の Scope が DB に残る。SDK は、それを引き取らない。
- **DB 全体に及ぶもの。** ターンの保存の前に、重複よけの鍵がどの Scope にあるかを `memnive-core` に尋ねる。この照会は DB のすべての Scope を対象にし、原文は読まない。鍵には、その Scope の ID を混ぜてあり、ホストの鍵とは一致しない。覚え書きを保存順に読む速さは、DB 全体の原文の量に左右されうる。量の多い DB では、測っていない。

## 5. 規則

### 5.1 Belief の状態

`BeliefScope` は、共通の `Global` と、相手に限る `Partner` の 2 つである。`Belief.evidence`（`BeliefEvidence`）は、その考えに直接結んだ痕跡を、支持（`Support`）と反証（`Counter`）に分けた集計である。向き（`Stance`）ごとの `EvidenceTotals` に、件数、異なる会話の数、最初と最後の発言の時間幅、重みの合計を持つ。痕跡 1 件の重みは、0.5 である。

裏づけは、次の 3 条件をすべて満たす、最大の単位で数える。1 単位にも届かなければ 0 である。1 単位以上を、多様と呼ぶ。数は、SDK の中で固定している。

| 裏づけ | 異なる会話 | 時間幅 | 重みの合計 |
|---|---|---|---|
| 1 単位 | 3 つ以上 | 24 時間以上 | 1.5 以上 |
| 2 単位 | 6 つ以上 | 48 時間以上 | 3.0 以上 |

`Belief.status`（`BeliefStatus`）は、読むたびに決まる。棄てたものは、`Archived` である。開いている相手ごとの考えと、固定の Seed は、次の順で判定する。

1. Seed 以外で、支持が多様でなければ、仮説（`Hypothesis`）である。
2. Seed 以外で、作るときに処理済みの痕跡を支持として結び、そのあとの提案で未処理の痕跡を支持に結んでいなければ、仮説である。
3. 反証が多様で、反証の重みが支持の重みの半分以上なら、係争（`Contested`）である。
4. 相手に限った考えで、最後の支持より後の反証だけが多様なら、係争である。比べるのは発言時刻で、同時刻は後に入れない。
5. それ以外は、`Active` である。

2 の確認は、内省とホストの提案に共通である。作成時に未処理の痕跡だけを結んだ考えには要らない。確認を失った考えは、共通の考えの判定でも支持を数えず、反証は数える。

4 は、時間の窓を使わず、相手に限った考えにだけ適用する。4 だけで係争になった考えは、取って代わる関係（5.3）、経験則の判定（5.4）、文字予算での経験則の時刻（5.6）では、`Active` として読む。新しい支持 1 件で 4 は外れるが、3 を満たせば係争は続く。最後の支持を忘却すると、それより前の反証も 4 に入りうる。

`Active` と `Contested` を、確立していると呼ぶ。Seed は、支持がなくても確立している。Seed の証拠は、相手をまたいで集計し、相手と会話の ID の組で会話を数える。Seed にも係争はある。Seed 以外の共通の考えと、変わりうる初期の考えは、相手ごとの単位を合わせて判定する（5.4）。

### 5.2 提案の検査

`Proposal` は、`id`、組み立ての基準にした `base_version`、処理済みにする痕跡の `reviewed_trace_ids`、読んだ発言の `read_inputs`、操作の並び `operations` を持つ。

- `ProposalId::new()` は UUID v4 を作る。再送時だけ同じ ID を使う。適用済みの `ProposalId` なら、版や内容を照合せず、記録から同じ `Applied` を返す。作成時の ID は、その考えがもうなくても返す。
- 新しい提案は、版が一致し、処理対象が 1 件以上あることを要する。すべて、同じ相手の、実在する未処理の痕跡である。重複は許さない。ホストの提案では、複数の会話にまたがってよい。
- 操作は、並びの順に検査して実行する。1 つでも却下なら、全体を取り消し、対象は未処理のままにする。`ApplyOutcome` は、適用なら `Applied`、却下なら理由を伴う `Rejected` である。

| `Operation` | 条件と働き |
|---|---|
| `CreateBelief` | 両端の空白を除いた文が 1〜500 字で、CR と LF を含まず、支持が 1 件以上ある。作成時に結ぶ痕跡は、反証も含めて生成元（`origin` が真）とする。同じ提案の `LinkBelief` で、作った考えに結ぶ痕跡も、生成元とする |
| `LinkBelief` | 開いている、共通かその相手の考えに、1 件以上結ぶ。Seed にも結べる。既存の考えでは生成元にしない |
| `LinkValue` | Seed にある、`HardBoundary` 以外の価値観に、処理対象の痕跡を 1 件以上結ぶ |
| `ArchiveBelief` | 操作の時点で、その相手に限った、開いている仮説だけを棄てる。行と台帳は残る |

`Link` は、痕跡の ID と向きの組である。向きによらず、同じ考えか同じ価値観に、同じ痕跡を二度は結べない。処理対象の痕跡と、証拠に結ぶすべての痕跡について、実在と持ち主を調べる。忘却済みか、相手の会話の Scope に原文がなければ、`MissingUtterance` で却下する。

`read_inputs` は、提案を組むときに読んだ相手の発言と人格の応答の ID である。重複はまとめる。その相手の会話の Scope に原文があり、同じ相手の出所の記録があり、忘却されていないことを要する。欠ければ `MissingReadInput` で却下する。覚え書きと背景は入れられない。

- ホストは、応答と提案を一緒に作るときに見せた発言（`recent`、`memories`、考えに添えた `said` など）と、5.6.1 で読んで提案に使った会話の原文の ID を入れる。内省は 5.9 による。証拠に結べるのは、痕跡のある相手の発言だけである。
- 適用時に、新しい考えごと、既存の考えや価値観への結びつきごとに記す（5.10）。同じ提案で作った考えに証拠を結ぶときは、考えにだけ記す。空なら記さない。

内省は、その相手に限った考えだけを作る。新しい考えには、今回の処理対象から支持を 1 件以上要する。考えには処理対象を結べるほか、同じ考えに同じ向きで処理対象も結ぶ場合に限り、入力にある前の会話の痕跡を結べる。ホストの `apply_proposal` は、`ProposedScope::Global` も指定でき、考えには同じ相手の処理対象外の痕跡も結べる。価値観は、どちらも処理対象に限る。

適用すると、対象の痕跡に `reviewed_at` を記す。借りた DB の形で発言を分けて読むときは、途中の片も元の痕跡を対象として検査し、最後の片でだけ処理済みにする（5.9）。その相手の失敗回数、必要なバイト数と入力拒否の印を消去し、版を進め、対象と操作を記録する。操作が 0 件でも、この処理を行う。

### 5.3 取って代わる関係

新しい考えを作るときに、`replaces` で、古い考えを 1 つ指せる。両方とも、同じ相手に限る。指す先は、開いている、Seed 以外の考えである。仮説でもよい。古い方の文、台帳、状態は、そのまま残る。

内省には、好みが別のものに移ったときに使い、古い方に反証も結ぶよう求める。条件つきの好みや、その場かぎりの例外には使わないよう求める。反証は適用の条件ではない。

新しい方を作るときに結んだ支持のうち、最後の発言時刻を起点とする。古い方への支持に、起点より厳密に後の発言が 1 件でもあれば、「後の支持あり」とする。結んだ時刻は使わない。

| 新しい方の状態 | 後の支持 | 古い方を応答から外すか | まとめの候補と状態の計算で、古い方を取って代わられたものとするか |
|---|---|---|---|
| `Hypothesis`、`Archived` | 問わない | 外さない | しない |
| `Active`、`Contested` | なし | 外す | する |
| `Active` | あり | 外さない | する |
| `Contested` | あり | 外さない | しない |

関係ごとに、読むたびに判定する。古い方を指すものが複数あれば、1 つでも外す条件を満たせば外す。後の支持が忘却でなくなれば、再び外れうる。新しい方がなくなれば、その関係では外さない。

### 5.4 人格自身の経験則と、まとめる手順

人格自身の経験則は、共通の、Seed 以外の `Belief` である。まとめたものも、ホストが直接作ったものも、状態の規則は同じである。

**支えと反対。** 経験則自身の台帳と、その元になった、開いている考えの台帳を合わせる。向きごとに、同じ痕跡は 1 回だけ数える。相手ごとに、次のどちらかに分ける。

- 反証が多様で、その重みが支持の半分以上なら、反対である。開いている元のどれかが、取って代わられている相手も、反対である。反証の単位を、最低 1 単位として、反対に数える。その相手の支持は数えない。
- それ以外は、支持の単位を、支えに数える。

その経験則を対象に持つ、`Active` の例外（下の「反証からの例外」）があれば、例外の台帳（例外と、開いている元）の支持の痕跡を、上の反証から除く。確認待ち（5.1 の 2）の考えの支持は、除く痕跡にしない。支持は除かない。例外の状態は、その例外を対象に持つ例外まで含めて、先に決める。例外が `Contested` か `Hypothesis` なら、除かない。

支えの合計が 2 未満なら、`Hypothesis` である。2 以上なら確立する。そのうち、反対の合計が支えの半分以上なら `Contested`、それ以外は `Active` である。状態は、どの相手について読んでも同じである。

経験則が確立しても、反対する相手の応答には渡さない。ほかの相手の応答には、支えが反対を上回るときだけ渡せる。反対が支え以上でも、確立していれば `Contested` のまま内省に見え、直接、支持と反証を結べる。

**変わりうる初期の考え。** `Seed.revisable_beliefs` は、初期の支え 2 単位を毎回足し、経験則と同じ規則で判定する。痕跡も時刻も作らない。証拠がなければ `Active` である。

ほかに支持がなければ、1 人の反証が 1 単位に届くと `Contested` になり、その相手には渡らず、2 単位でだれにも渡らない。別の相手の支持が 1 単位あれば、1 人の反証だけで全員への見送りにはならない。支持の増加や反証の忘却で、また渡りうる。文は変わらず、後継の考えもできない。反証が 1 単位に届いた相手の経験からは、下の「反証からの例外」で、別の経験則が並びうる。その例外が `Active` のあいだ、例外が支持に持つ反証は数えない。取って代わる関係、棄却、人の手による削除の対象にはできない。

**まとめる手順。** `run_consolidation_step` は、発言を処理せずに、相手ごとの考えから、経験則を作る。答えていない「反証からの例外」の材料、「既存の経験則を、例外と認める」材料があれば、この順に、先に扱う。

1. 全相手から、`Active` で、取って代わられておらず、まだまとめの元になっていない、相手に限った考えを集める。最後の支持より後に反証があるものは除く。比べるのは発言時刻で、同時刻なら除かない。同じ条件の `Hypothesis` も、支持が 1 件以上あり、5.1 の 2 で仮説になっているのでなく、5.1 の 3 の反証の条件に当たらず、同じ相手に `Active` の候補があるときに限り、候補に加える。
2. 相手ごとに、候補の台帳を合わせた支持の単位を数え（向きごとに同じ痕跡は 1 回。相手ごとに最大 2）、合計が 2 未満なら、モデルを呼ばず `None` を返す。反証は、ここでは見ない。候補の ID と単位、既存のまとめの ID、相手ごとの合わせた単位の並びが検討済みの控えと一致しても `None` を返す。参考は控えに含めず、ID だけの控えには ID の並びで照合する。
3. 次の材料を、5.9 の「入力の形」で渡す。発言の原文や反証の数は渡さない。
   - 候補（`## candidates`）は、簡易 ID（`b1`、`b2` など）、相手の ID に代わる入力内の印（`partner`。`p1`、`p2` など）、単位（`backing`）、文である。仮説の単位は 0 である。
   - 参考（候補ごとの `#### related`）は、候補と向きを問わず証拠の痕跡を 1 つ以上共有する、同じ相手に限った考えである。開いていて確立し、取って代わられておらず、候補でないものの文だけを、候補ごとに ID 順で添える。なければ欄を省く。
   - 既存の経験則（`## rules`）には、確立を失ったものや見送ったものも含め、まとめた経験則、ホストが直接作った経験則、変わりうる初期の考えの文を入れる。固定の Seed の考え（`## seeds`）も文だけを渡す。
4. 返答の `create` の各項目に、両端の空白を除いて 1〜500 字で CR と LF を含まない文と、空でない元の一覧（`sources`）を要する。元は、候補の簡易 ID に限る。同じ簡易 ID は、返答全体で 1 回までである。
5. 1 つの経験則の元は、単位が 1 以上の候補を 1 つ以上含むことを要する。さらに、元の台帳を合わせて、作成時に確立することを確かめる。同じ相手の候補だけでも、台帳を合わせて 2 単位に届けばよい。1 組でも通らなければ、どれも作らない。
6. 元を固定し、元の考えと証拠は残す。新しい経験則に直接の証拠はない。経験則ごとに、見せた全候補と全参考の ID を `belief_read` に記す。既存の経験則は記さない。1 件以上作れば、版を 1 つ進め、作成した ID と元の ID を記録する。

人格自身についての考えも同じ規則で候補になる。モデルには、相手が違っても成り立つ、同じ向きの経験をまとめるよう求める。同じ相手の、題材だけが違う考えは、共通する条件と向きが読み取れれば、その広さで 1 つにまとめてよく、条件を落として広げない。仮説だけでは作らない。特定の相手との関係や出来事、1 人の好みや事情を一般化せず、相手を特定できることは書かない。参考は、範囲を狭めるか、まとめないかの判断にだけ使い、参考だけにある結果や条件を足さない。既存の経験則や Seed と同じ意味の文、Seed と逆向きの文は作らない。以上はモデルへの指示である。文の意味はコードでは検査しない。

適用時に、基準の版が違えば `StaleVersion`、いまの人格の未回答の材料と違えば `StaleMaterial` で却下し、検討済みにしない。材料の照合には、モデルに見せない考えの ID を使い、参考の ID も含む。同じ組への 2 度目の返答は通らない。別の人格で作った材料も、組が同じなら同じに扱う。

提供元が出力上限による打ち切りを知らせたとき（`stop_reason` が `max_tokens` または `length`）も、リース、版、材料の順に照合する。`LeaseLost`、`StaleVersion`、`StaleMaterial` で却下した回は、打ち切り回数を変えず、検討済みにしない。

本文が空などの理由で `InvalidResponse` になり、出力トークン数（`output_tokens`）が報告された回も、リース、版、材料の照合が通れば打ち切りの回数に含める。リースを失っているか、出力トークン数が不明なら、`Failed(InvalidResponse)` を返し、回数を変えず、検討済みにしない。

打ち切りに数えた回は、返答を読まずに毎回 `Failed(InvalidResponse)` を返し、呼出しと使用量を記す。回数は、まとめの候補（検討済みの控えと同じ組）、例外の束（経験則と相手と束の考えの ID）、例外かを問う組（両方の経験則の ID）ごとに数える。最初の 2 回は再び問える。3 回目（`CONSOLIDATION_TRUNCATION_LIMIT`）でその材料を検討済みにし、回数を消す。版は進めず、次の回は残りの材料を扱う。

忘却・管理操作・仮説の期限切れで考えを消した場合、その ID を含む材料の打ち切り回数だけを消す。覚え書きだけの忘却や削除のない再実行では維持する。

打ち切られていない返答は、照合が通ればその材料の打ち切り回数を消す。空の提案（`NoProposal`）、読めない返答（`Invalid`）、内容の却下（`Rejected`）でも検討済みにする。この 3 つでは版は進まない。

`run_consolidation_step` は、仕事がなければ `None`、進めたら `ConsolidationRun` に使用量と `ConsolidationResult` を返す。作成は `Applied`、既存の経験則の例外認定は `Recognized { exception, rule }` で、どちらも呼出しの記録は `applied` になる。入力を縮めない。上限を超えれば、必要なバイト数と上限を持つ `ConsolidationInputTooLarge` を返す。許可を問わず、モデルを呼ばず、呼出しの記録も検討済みの控えも書かないので、同じ入力と上限では、次の回も同じになる。許可と使用量は 5.9 に従う。許可がないときと生成に失敗したときは、上記の打ち切りと空の応答が合わせて 3 回に達したときを除き、検討済みにしない。呼出しの記録に相手の ID はなく、版や材料の不一致は `rejected` と記す。適用、検討済みの控え、打ち切り回数の更新は、呼出しの記録と同じトランザクションで行い、記録に失敗すればどれも残らない。

**反証からの例外。** 経験則の台帳（自分と、開いている元）で、ある相手の反証が 1 単位以上あれば、その経験則と相手が合図になる。反対（反証が支持の半分以上）でなくてよい。手順 1 の候補の条件に当たる、その相手の考えのうち、その反証の痕跡を支持として持つものを、ID 順に束ねる。束を元にした経験則が、手順 5 の規則で作成時に確立するときだけ、次の材料をモデルに渡す。

- 経験則の文（`## rule`）、束の文（`## cases`）、ほかの経験則の文（`## rules`。なければ節ごと省く）、固定の Seed の文（`## seeds`）。ID、相手の印、単位、発言の原文は渡さない。
- モデルには、束の全体に共通する条件と向きを読み取り、その条件では経験則と違うことが起きやすい、という経験則を 1 文で書くか、書かないかを求める。元は選ばせない。相手の好みや考えをそのまま一般化せず、条件を落とさず、一部の題材に狭めないよう求める。以上はモデルへの指示である。

返答は `statement` だけを持ち、文か null である。null なら作らない（`NoProposal`）。`statement` が欠けた返答は、読めない返答である。適用は手順 5〜6 と同じで、元は束、読んだ記録は束の ID である。作るときに、直接の証拠は結ばない。経験則の文と台帳は変えない。例外と対象の経験則の組を `belief_exception` に記す。例外が `Active` のあいだ、経験則の状態は、上の「支えと反対」により、例外が支持に持つ反証を除いて決まる。`list_consolidation_events` の変更には、例外の対象の経験則の ID（`exception_of`）を記す。

答えた束は、経験則と相手ごとに、直近に答えた束で控えを上書きする。いまの束が直近に答えた束の部分集合なら呼び直さず、新しい考えが束に入れば呼び直す。合図が複数あれば、経験則の ID、相手の ID の順で 1 つだけ扱う。答えていない例外の材料があれば、手順 1〜6 のまとめより先に扱う。版と材料の照合、検討済みにする場合、許可と呼出しの記録は、まとめと同じである。

**既存の経験則を、例外と認める。** 反証からの例外の材料がなければ、次に、経験則 R と、ほかの経験則 G の組を探す。R は、固定の Seed でなく、閉じていない経験則で、状態は問わない。ある相手について、R の台帳（自分と、開いている元）の反証が 1 単位以上あり（例外が説明した反証も数える）、その反証の痕跡を、G の台帳（G と、開いていて確認を待っていない元）が支持として持つとき、組になる。G は、Seed でない経験則で、R より新しく、`Active` で、まだどの経験則の例外でもないものに限る。まとめの候補は問わないので、その相手の考えがすべて元になっていても探す。答えていない組が複数あれば、R の ID、G の ID の順で 1 つだけ扱う。

- 経験則の文（`## rule`）と、G の文（`## existing`）だけを渡す。ID、相手、証拠は渡さない。
- モデルには、2 つの問いに、互いに独立に答えるよう求める。条件は、行いを選ぶ前の状況（誰が、何をしていて、どんな場か）で、勧める行いと予測する結果を含めない。以上と次の 2 つは、モデルへの指示である。R の失敗が G の証拠でもあることは、伝えない。
  - `narrower_conditions`: G が当てはまる状況が、どれも R の当てはまる状況で、R の状況の一部を外すか。同じ、広い、一部が外にはみ出す、関係がない、のときは偽。
  - `different_outcome`: G の状況では、R の勧める行いが R の予測する結果をもたらさないか、ほかの行いの方がその結果をよくもたらす、と言うか。同じ向きの同じ結果を言う（強さが違っても）、別の事柄の結果を言う、ほかの行いもうまくいくと言うだけ、のときは偽。条件が狭いかどうかに関わらず答える。
  - どちらも、迷えば偽と答える。

返答は `narrower_conditions` と `different_outcome`（どちらも真偽）だけを持つ。両方が真なら、G を R の例外として `belief_exception` に記し、版を 1 つ進める。`list_consolidation_events` の変更には、G の ID、空の元、`exception_of`、`recognized`（真）を記す。G の文、元、証拠は変えない。結果は `Recognized` で、例外と対象の ID を持つ。呼出しの記録の結果は、作ったときと同じ `applied` である。どちらかが偽なら `NoProposal` で、版は進まない。認めた G は、ほかの例外と同じに扱う。

答えた組は、真偽と読めない返答を問わず控え、問い直さない。この控えと束の控えは別で、一方を答えても、もう一方を答えたことにはしない。許可がないとき、生成に失敗したとき、版や材料が合わないときは控えず、また問う。ただし、打ち切りと上記の空の応答が合わせて 3 回に達したときは、その組を控える。どちらかの考えを忘却や人の手で消すと、その組の控えも消える。

**材料だけを作る。** `prepare_consolidation` は、反証からの例外、例外と認めるかの組、手順 1〜3 の順に従い、`None` か、基準の版と、モデルに渡す `ReflectionRequest` を持つ `ConsolidationMaterial` を返す。モデルを呼ばず、許可も大きさも確かめず、検討済みの控えも書かない。全相手の材料を含みうるため、ホストのモデルで応答を作る呼出しには混ぜない。

`ConsolidationMaterial` の `base_version()` と `request()` で版と要求を読める。`apply_consolidation_reply` は、ホストのモデルの返答に、手順 4〜6 を適用する。例外の材料には、反証からの例外の規則（`statement` は文か null で欠けてはならず、ほかの欄は書けない、文は両端の空白を除いて 1〜500 字で CR と LF を含まず、元は束）を適用する。例外と認めるかの材料には、上の規則（返答は 2 つの真偽だけで、両方が真のときだけ認める）を適用する。返答の形は、材料の `ReflectionRequest` が持つ。ほかの形の返答は読めない返答で、その組は答え済みになる。版と材料の照合、検討済みの控えの扱いも同じである。どちらの入口も呼出しの記録は作らない。

### 5.5 Value の段階のずれ

価値観の `Rigidity` は、必ず守る境界（`HardBoundary`）、中心となる価値（`CoreValue`）、好み（`Preference`）である。境界には、証拠を結べず、段階も動かない。

価値観の段階は、何を大事にするかの粗い優先度である。場面と、人格の選び方や勧め方と、結果のつながりは、相手に限った考えと、そこからまとめた経験則が持つ（5.4）。

**何を結ぶか。** 内省で価値観に結ぶのは、その価値を優先した選択や譲った選択の結果として、何を得たか、何を失ったかを具体的に伝える相手の発言だけである。選択は、渡した会話の先の発言や人格の応答から読んでもよい。

| 選択 | 支持 | 反証 |
|---|---|---|
| その価値を優先した | その価値が大事にするものを得た | ほかの大事なものを失った |
| その価値を譲った | その価値が大事にするものを欠いて困った | ほかの大事なものを得た |

- 意見、頼み、予定、仮の話、礼や同意だけの発言は結ばない。成否だけの話、その価値を優先したがやり方が合わずに満たせなかっただけの話、選び方と関係のない出来事で決まった話も除く。
- 同じ発言が同じ価値について利得と代償の両方を伝えれば、結果を決めた側だけを結ぶ。決められなければ結ばない。ほかの価値には、その価値を優先したか譲ったかも読めるときだけ結ぶ。
- やり方や場面は考えに結ぶ。同じ発言を考えと価値観の両方に結んでよいが、支持と反証は別々に判定する。

以上はモデルへの指示である。同じ発言を同じ価値に 2 つの向きで結ぶ提案は、検査で却下する（5.2）。

**どう数えるか。** 価値観ごとに、残った証拠を読むたびに相手別に集計する。支持が多様で、反証が多様でないか、反証の重みが支持の半分未満なら、支持の単位を上向きに数える。下向きは支持と反証を入れ替える。両方が多様で、互いの重みの半分以上なら、上下とも 0 単位である。

| 上向きの合計 `up_units` | 下向きの合計 `down_units` | `seed_level` からのずれ |
|---|---|---|
| 2 以上 | 2 未満 | `value_shift_steps` 段階上 |
| 2 未満 | 2 以上 | `value_shift_steps` 段階下 |
| 2 以上 | 2 以上 | なし |
| 2 未満 | 2 未満 | なし |

向きの判定は全人格に共通である。`value_shift_steps` は Seed からの距離で、段階は 5 段階の端で止まる。証拠の増減で一度に動く幅は、この数の 2 倍までである。設定が 2 で Seed が中くらいなら、最高から最低まで動きうる。設定が 0 なら段階は動かないが、境界と違い証拠を残し、上下の単位を数える。Seed の数値は動かさない。

`list_values` は、Seed の段階、いまの段階（`level`）、上下の単位を返す。応答と内省には、いまの段階を語で渡す。動く段階の数は、どちらにも渡さない。段階の理由や証拠の発言は、価値観の欄には添えない。

### 5.6 応答用の文脈

`prepare_turn_context` は、`TurnContextInput` の `partner_id`、`session_id`、`query`、`belief_budget`、`min_similarity`、`lexical_filter`、`preferred_directory` を使う。`TurnContextInput::default()` では、相手と会話の ID と問いは空の文字列で、残りはすべて `None` である。材料を次の欄に分ける。

| `TurnContext` の欄 | 中身 |
|---|---|
| `learning_direction`、`learning_direction_revision` | 実効の方針と改訂番号（初期値 0）。固定の考えと譲れない価値観を優先し、方針は独立した資料として扱う |
| `profile`、`traits`、`values`、`voice` | プロフィール、気質（`ContextTrait`）、価値観（`ContextValue`）、普段の話し方 |
| `beliefs` | 固定の Seed の全部と、変わりうる初期の考え、共通かその相手の考えのうち、確立していて選択に残ったもの |
| `has_belief_candidates: bool` | 固定の Seed を除き、見送りと取って代わられたものを外したあと、文字予算を当てる前に、変わりうる初期の考えか学んだ考えの候補があるか。選択時にも分かり、予算で全部落ちても真のままである |
| `replaced`、`withheld`、`omitted` | 取って代わられて外れたもの、反対で見送った共通のもの、文字予算で入らなかったものの ID を、それぞれ ID 順で返す |
| `recent` | 指定の会話の、直近のやり取り |
| `earlier` | その相手との、ほかの会話から選んだ原文。単独の `Psynive` では、指定の会話より前のものに限る |
| `same_directory_earlier: HashSet<InputId>` | 指定のディレクトリと鍵が一致する `earlier` の原文の ID。選択時は全候補、選択後は残ったものだけを対象とする。指定がないときと単独の `Psynive` では空 |
| `host_replies` | 借りた DB で、`earlier` と `memories` のうちホストに帰属する応答の ID。配信を確認できなかった場合も含め、`ContextDelivery::NotSupplied` の応答が該当する。選択時は `earlier` の候補だけを対象とする。単独の `Psynive` では空 |
| `earlier_pairs` | 借りた DB で、応答の ID から対になる発言の ID への対応。選択時は両方が `earlier` の候補にある組、選択後は両方が残った組だけを含む。単独の `Psynive` では空 |
| `previously_available_earlier` | 借りた DB で、この相手と会話に、`ContextDelivery::Supplied` のターンの発言の痕跡が残っているときだけ値を持つ。その最後のターンの文脈を用意した時点で、すでに `earlier` の候補だったと見なす発言と応答の ID である。候補だったと見なすのは、応答の時刻とメモリの保存の時刻がどちらもそのターンの発言より前で、ターンの保存も先のものである。同じ時刻は含めない。実際に選ばれたか、届いたかは表さない。選択時は全候補、選択後は残ったものだけを含む。残っていない会話と、単独の `Psynive` では値がない |
| `memories`、`semantic` | 問いで検索した過去の発言と応答（組で添えた応答を含む）と、意味検索の状態 |
| `earlier_deduped_memories: usize` | 会話の検索に直接当たり、`recent` か選択後の `earlier` にあるために外した原文の ID の数。同じ ID は 1 回だけ、応答を添える前、5 件に限る前に数える。選択時と会話を検索しないときは 0 |
| `notes` | その相手についての、ホストの覚え書き |
| `background` | 問いで検索した、共通と、その相手の背景 |

**直近の会話と検索。** 直近の会話、語の一致と意味の検索結果、考えに添える発言には、その相手の出所の記録があり、忘却されていない原文だけを使う。指定の会話で、相手の発言のうち、痕跡の発言時刻が最新のものを起点とする。同時刻なら、痕跡の ID が大きい方を取る。起点と、その前 20 件、後ろ 50 件までを読む。起点がなければ、`recent` は空である。

`earlier` は、5.9 の「会話を選ぶ」の手順 4 と同じ規則で選ぶ。ただし、処理済みかを問わない。単独の `Psynive` では、内省と同じく、指定の会話の最初の痕跡より前から選ぶ。まだ痕跡がなければ、その相手の全痕跡から選ぶ。指定の会話は除く。選んだ発言と添える応答は、同じ原文をまとめ、発言時刻の古い順に並べる。同時刻なら内省の並びを保つ。文字予算で `recent` と `earlier` は縮めない。

借りた DB の形では、`recent` はいつも空で、指定の会話の原文を `memories` と `said` にも入れない（4 の「借りた DB で動く人格」）。`earlier` は、指定の会話の最初の痕跡で区切らず、指定の会話を除いた、その相手の全痕跡から選ぶ。指定の会話が始まったあとに、ほかの会話で話されたターンも入る。内省の `earlier` は区切ったままである。`earlier` では、3 会話と 20 発言を選ぶ前に、本文を片づけた発言を外す。`said` の証拠の発言は片づけの対象外であり、添える原文がなければ `Error::UtteranceMissing` を返す。`search_memories` と `find_memories` に片づけた原文は出ない。その ID を `memory_context` に渡すと `Error::UtteranceMissing` を返す。

**ディレクトリを優先する。** 借りた DB で `TurnContextInput.preferred_directory: Option<[u8; 32]>` に鍵を指定すると、`earlier` と `memories` で同じ鍵の組を先に選ぶ。ほかの鍵の組と鍵がない組も使える。単独の `Psynive` では指定を使わない。

- `earlier` は、3 会話と 20 発言に限る前に、鍵が一致する発言から上と同じ新しい順で選ぶ。空きがあれば、残りの発言から新しい順に会話を補い、選んだ会話の中から発言を補う。一致する発言があれば、間の発言が抜けることがあるため、選んだ各発言の直前と直後を 1 件ずつ読む。添えた応答の鍵は、その応答自身の組で調べる。重複を除き、返す順は上と同じく古い順である。一致する発言がなければ、通常の手順で選ぶ。
- `memories` は、検索に当たった中から、指定の会話と重複を外したあと、5 件に限る前に、鍵が一致する発言と応答を先にする。一致するものの中でも、それ以外の中でも、検索の順を保つ。

`Psynive::prepare_turn_context_with_selection` は、`earlier` の候補を古い順に `select` に渡す。`EarlierSelection.included` に ID がある候補だけを `earlier` に残し、`output` を結果と一緒に返す。`memories` と `said` からは、`recent` と選択後の `earlier` にある原文を除く。外した原文が `said` に入れば、その本文も文字予算に含める。

**問いに合う原文を絞る。** `TurnContextInput.lexical_filter` は会話と背景の検索に、`SearchBackgroundsInput.lexical_filter` は背景の検索に使う。どちらも `Option<LexicalFilter>` で、`None` なら `memnive_core::Core::search` で探す。`Some` なら `Core::search_relevant_memories` に渡し、1 つの箇所で、絞り込みに使える語が問いの語のうち `min_coverage` 以上の割合で一致したものか、意味で直接一致したものに限る。絞り込みに使えるのは、当たった原文が 5 件以下の語か、その原文自身を除いた出現率が `max_prevalence` 以下の語である。どちらの値も 0 以上 1 以下とし、範囲を外れれば、検索しないときでも `Error::Invalid("min_coverage")` か `Error::Invalid("max_prevalence")` を返す。

会話用の Scope があり、問いに空白以外の文字があれば、その相手の会話用の Scope 全体から、原文を最大 20 件検索する。借りた DB の形では、外す会話が上位を占めてもほかの会話に届くように、最大 100 件検索する。上の条件に合わないものと、`recent` か `earlier` にあるものを除き、ディレクトリの優先を反映した検索の順に、添える応答を含めて 5 件まで返す。検索しなければ、`semantic` は `NotRequested` である。会話の埋め込みを許した `Embedding` を渡すと意味でも検索し、それ以外は語の一致だけで検索する。原文の Vector は `run_vector_step` で作る。会話と背景の検索では、問いの Vector を使い回せるときは使い回す。類似度の下限は 5.8.1 による。

**応答を組で添える。** 借りた DB で `lexical_filter` が `Some` のときだけ、[matching_messages](../../crates/psynive-core/src/context/messages.rs) は、検索に当たって残った発言の ID（`utterance_id`）から、その相手の `shared_turn` で `text_state` が `present` の組をまとめて引く。

- 発言と応答の出所がその相手の発言と応答で、どちらも忘却されておらず、応答も選択後の `earlier` にないときは、応答が検索に当たらなくても、保存した応答（`reply_id`）を発言の直後に添える。ホストに帰属する応答も添え、その ID を `host_replies` に入れる。
- 両方が当たったときは、順位が高い方の位置に、発言、応答の順で 1 回だけ入れる。残りが 1 件分なら組ごと飛ばし、単独で入る原文を続けて探す。応答だけが当たっても発言は添えない。組にならない原文は、直接当たって上の条件を満たしたものだけを 1 件ずつ選ぶ。

**係争と発言。** `ContextBelief` は、`scope`、`id`、`statement`、`is_seed`、`contested`、`exception_of`、`said` を持つ。仮説と棄てた考えは、応答の材料にも、外した考えの ID 一覧にも入れない。

- 固定の Seed は、係争でも `contested` を偽にし、発言を添えない。変わりうる初期の考えと、Seed 以外は、係争なら真にする。係争の強さや、証拠の数は渡さない。
- `ContextBelief.exception_of` は、この文脈で効いている例外の関係である。その考えが `Active` の例外で、元の経験則も、文字予算を当てたあとの同じ文脈に残っているとき、元の ID を持つ。ほかは `None` である。元が仮説か、その相手に見送られたか、文字予算で落ちたときは、例外自身が文脈に残っても、`exception_of` は `None` である。係争の例外は反証を除かず、予算でも組にしないので、`None` にする。元が係争でも、文脈にあれば示す。例外の例外は、直接の元を指す。`None` は、保存した関係がないことを意味しない。保存した関係は `belief_exception_of` で読む。
- 例外が `Active` でも、その相手に見送られると、文脈に入らず、関係も示さない。それでも、5.4 の「支えと反対」で、例外が説明した反証は、元の経験則の反対に数えない。
- `ContextBelief.said` には、その考えと、開いているまとめの元に結ばれた、いまの相手の発言だけを添える。支持と反証の両方を対象にする。向きの印は付けない。
- 同じ原文の ID をまとめ、忘却済みと、`recent` か `earlier` にあるものを除く。考えごとに、発言時刻が新しい方から 3 件まで取る。同時刻なら痕跡の ID が大きい方を先に取る。返すときは、逆にして古い順にする。
- `Message` は、`input_id`、`speaker`、`text`、`occurred_at` を持つ。同じ発言が、複数の考えや、`said` と `memories` の両方に入ることがある。

**文字予算。** 取って代わる関係と、共通の考えへの反対で外すものを決め、発言を添えてから、予算を適用する。問いとの関連度では選ばない。

1. `TurnContextInput.belief_budget` が `None` なら、上限はない。指定があれば、考えの文と、添える発言の本文を、Unicode のスカラ値で数える。印や ID、ほかの欄は数えない。
2. 固定の Seed の分を先に引く。固定の Seed だけで予算を超えても、全部残す。変わりうる初期の考えは、ほかの考えと同じに扱う。
3. 残りに収まらなければ、最後の支持の発言時刻が新しい順に試す。同時刻なら、考えの ID が小さい方を先にする。まとめは、自身への支持と、取って代わられていない `Active` の元への支持のうち、最新の時刻を使う。時刻のないものは、後に回す。
4. 文と添える発言を、ひとまとまりで入れる。収まらないものは飛ばし、次を試す。返す順は、Seed の取り込み順、その後に、残った考えの ID 順である。
5. 経験則の反証を除いている `Active` の例外（5.4 の「支えと反対」）が予算の候補にあれば、その経験則は、例外と一緒にしか入れない。経験則を試すときは、まだ入っていない、要る例外（例外の例外を含む）と合わせて、ひとまとまりで試す。例外は、経験則なしで入ってよい。その相手に見送られて候補にない例外は、条件にしない。

#### 5.6.1 記憶を引く

ホストの AI は、応答に要る原文を、次の 3 つの入口で読める。検索と一覧では、`MemoryTargets` で会話、覚え書き、背景を組み合わせて選ぶ。既定は全部である。Scope の名前や ID は指定しない。

| 相手 X との会話で扱う Scope | X への応答のために読む | 忘却のために探す | 書く・消す |
|---|---|---|---|
| `partner-X` | X の出所の記録があり、忘却の控えがない発言と応答。前後の原文も同じ | 出所の確定していない原文も含む | SDK が保存する。人格側の忘却と後片付けを通して消す |
| `notes-X` | 忘却の控えがない全部を毎回保存順で渡す。語でも探せる | 含む | `record_note` で追記し、忘却と後片付けで消す |
| `background-X` | 現存する資料を検索して渡す | 含めない | 作者と運用の入口だけで追記・削除する。人格側の忘却を通さない |
| `background` | 現存する共通の資料を検索して渡す | 含めない | `background-X` と同じ |
| ほかの相手の Scope | 渡さない | 含めない | X の操作では変えない |
| Scope の管理と ID | 渡さない | 渡さない | SDK の中だけ |

背景の追記と削除は、相手と話す AI に開かない。忘却の候補は、応答用の読取りに使わない。

1 件の `MemoryItem` は、`input_id`、`source`、`occurred_at`、全文の `text` を持つ。`MemorySource` は保存時に確定した出所だけを表す。相手の発言（`Utterance`）と人格の応答（`Reply`）は、表示名が同じでも `recorded_input.owner` で区別する。覚え書きは `Note`、背景は `Background` に `BeliefScope` で共通か相手かを付ける。時刻は原文に付いたものだけを返し、時刻のない背景は `None` のままにする。

- **`Psynive::search_memories`** は `SearchMemoriesInput` と任意の `Embedding`、`Cancel` を受け、`SearchMemoriesOutput` を返す。入力には相手、問い、対象、件数（既定 20、1〜100）、任意の類似度の下限を指定する。下限は 5.8.1 による。`memnive-core` の一致の順を保ち、件数までの候補から読めるものと、意味検索の状態 `SemanticSearch` を返す。対象のうち、存在する会話か背景のどちらかで埋め込みを許していれば、検索全体に意味検索を使う。両方の原文に保存済みの Vector があれば、両方が意味で当たりうる。問いの Vector は使い回す。覚え書きは語の一致だけで探す。
- **`find_memories`** は `FindMemoriesInput` と `Cancel` を受け、`MemoryPage` を返す。相手と対象に加え、任意の語、期間、続きの札を受ける。指定した語をすべて含むものを、新しい順に最大 20 件返す。期間は UTC の Unix ミリ秒で `from` を含み `to` を含まない。時刻のない背景は並びと期間の判定に保存時刻を使う。読めないものを除いて空になったページは、結果があるか続きが尽きるまで進める。`next_cursor` は中身に頼らずそのまま渡す。相手、対象、語、期間が変わると使えない。単体・共有とも、カーソル全体の上限は相手 ID と対象の指定から作るプレフィックスのバイト数に 1,024 バイトを加えた値である。上限超過やプレフィックスの不一致は `Error::Invalid("cursor")` になる。続きでも Scope を解決し直し、いま読めるかを照合する。
- **`memory_context`** は、相手、起点の `InputId`、前後の件数（それぞれ 0〜50）を受ける。起点を含む同じ会話の原文を会話の順に返す。人格の応答も起点にできる。起点がその相手に渡せる会話の原文でなければ失敗する。前後の窓からも、読めない原文を除く。前後とも 0 なら起点の全文だけを読める。

### 5.7 覚え書き

`record_note` は、相手、自由な文、時刻、任意の重複防止のキーを受け取る。覚え書きは、ホストが、その相手について、続けて伝えたい材料である。1 回で伝えられた、今後も続く頼みなどを書き留める。会話の ID や話し手は付けない。保存時に、人格側に出所や痕跡を作らない。内省やまとめの入力にも使わない。

`list_notes` と `TurnContext.notes` は、相手の専用の Scope から、忘却済みを除く全部を保存順で返す。Scope がなければ空である。件数や文字数の上限はなく、会話、問い、文字予算によらない。話し手は空文字である。

種類や有効期限、取り下げの印はない。ホストは取り下げも別の文で追記できる。SDK は根拠や有効性を検査せず、何がいまも有効かはホストの AI が読む。元の会話や同じ内容の考えとは、別々に忘却する。

### 5.8 背景

`record_background` は、範囲（`BeliefScope`）、自由な文、任意の時刻、任意の重複防止のキーを受け取る。`record_backgrounds` と `Persona::create` は、時刻と文から同じ重複防止のキーを作る。背景は、作者や運用者が、要るときに読ませたい資料である。原作の資料、キャラシート、台詞集などを、読ませたいまとまりごとに分けて保存する。SDK は、分割も、要約も、分類もしない。話し手と会話の ID は、付けない。時刻のない資料に、時刻を補わない。人格側には、出所も痕跡も作らない。内省やまとめの入力にも使わない。いつでも追記できる。

**`prepare_turn_context` での検索。** 問いに空白以外の文字があれば、会話の有無によらず、会話とは別に、共通とその相手の背景を一緒に検索する。語の一致の絞り方は 5.6 による。背景を許した `Embedding` を渡すと、Vector を作った背景は意味でも当たる。類似度の下限は 5.8.1 による。

- 両方を合わせて、検索の順に 5 件まで返す。共通と相手のあいだに、最低の件数はない。一致の点が同じなら、時刻の新しい方を先にする。時刻のない資料は、保存の時刻で比べる。
- `Background` は、`scope`、`input_id`、`text`、`occurred_at` を持つ。`scope` は、保存した Scope を表す。文がその相手にだけ当てはまるかも、どちらを優先するかも、表さない。`text` は、抜粋ではなく、原文の全部である。
- 文字予算は、背景に効かない。

**削除。** `forget_background` は、範囲と `InputId` の並びを受け取り、その範囲の背景だけを削除し、削除した ID を返す。Scope がなければ空を返す。人格側に忘却の控えや操作の記録を残さず、版も進めない。`forget_execute` では削除できない。

元の資料や発言を忘却しても、背景そのものを削除するまで検索の対象に残る。削除と追記で実質的に書き換えられ、SDK は目的を問わない。

#### 5.8.1 モデルの設定と送信の範囲

[ModelsJson::read(dir)](../../crates/psynive-core/src/learning.rs) は人格のフォルダから `models.json` を読み、ファイルがなければ `Ok(None)` を返す。バイト列からは `ModelsJson::parse` で読める。`ModelsJson::is_enabled(job)` は節がないか `null` か `enabled: false` なら偽を返し、設定値の妥当性は検査しない。型を指定して読むには `section::<T>` に `Learning` を渡す。`Persona::learner` もこの読み方を使う。節を選ぶ前に、ファイル全体を JSON として読む。無効な節や選ばない節も含め、どの階層でも同じオブジェクト内に重複するキーがあれば、ファイル全体を読めない。節がないか、`null` か、`enabled: false` なら `None` を返す。選んだ節だけを型に読むので、ほかの節の型の誤りは妨げにならない。4 つの節の型は、型にない欄を受け付けない。有効な節で欄名を書き誤ると、その節のエラーになり、キーを引かず、モデルも呼ばない。読み捨てて既定の接続先に送ることはない。`ModelsJson` と `Persona::learner` は無効な節を型に読まないので、無効な節には古い欄を残せる。`ModelSettings` は serde で読み書きし、無効な節も型に読むので、型にない欄があれば全体を読めない。次の 4 節はどれも省ける。ない節は未設定で、`enabled: false` の節はモデルの値を残したまま無効になる。設定の保存と、どの処理を動かすかはホストが担う。人格の状態に有効・無効を記録しない。

| 節 | 型 | `enabled` 以外の項目 |
|---|---|---|
| `vector` | `VectorSettings` | `url`、`model`、任意の `api_key_env`、`dimensions`（1〜8192）、`max_chars`（1 以上）、`timeout_secs`（1〜1800、既定 30）、`texts_per_call`（1〜64、既定 8）、任意の `min_similarity`（0〜1）、`materials`（`conversation` と `background` の真偽を両方書く） |
| `reflection`、`consolidation` | 各節に独立した `GeneratorSettings` | `provider`、`model`、`api_key_env`、任意の `base_url` と `effort`、`timeout_secs`（1〜1800）、`input_limit_bytes`（1 以上） |
| `knowledge` | `KnowledgeSettings` | `model`（`gpt-6-luna` または `claude-haiku-5-5`）、任意の `api_key_env` |

各節の `build` に、変数名からキーを引く関数を渡す。キー名は空白だけのものと `=`、NUL を含むものを拒む。キーは空でなく、空白を除く ASCII の表示文字だけを許す。無効ならキーを引かず、呼び手も作らずに `Ok(None)` を返す。有効な節で必要なキーがない、知識のモデル ID が未知、値が範囲外のときはその節のエラーになる。埋め込みのキー名を省くと認証なし、知識で省くと `GenerationModel::default_api_key_env` の名前を使う。

内省とまとめる手順は `HttpReflectionGenerator` を使える。`GeneratorProvider` は `Anthropic`（JSON は `anthropic`、Messages API）と `OpenAi`（`openai`、Chat Completions）である。既定の接続先は各提供元の API で、`base_url` の末尾の `/v1` は省ける。指示文、入力、返答の Schema は手順が作ったものを使い、指定があれば `effort` をそのまま渡す。`Anthropic` には出力の上限（`max_tokens`）として 128,000 を送る。effort が高いと、考える部分だけで小さい上限を使い切るからである。出力の上限がこれより小さい古いモデル（Claude Haiku 4.5 など）では、要求が拒まれる。モデル名で指示や判定を変えない。Core の HTTP クライアントはリダイレクトと自動再試行を無効にし、応答本文が 16 MiB を超えると `InvalidResponse` を返す。[HttpReflectionGenerator](../../crates/psynive-core/src/http.rs) は両提供元の 2xx 応答でも、`error` が `null` 以外の値を持つか返答本文が空なら `InvalidResponse` とする。Anthropic では `stop_reason: "refusal"`、`text` ブロックの本文の欠落・型違いも拒む。空文字列のブロックは許し、全文を連結した結果が空なら拒む。HTTP 応答の受信完了と取消しが重なった場合は、受け取った応答を解析し、返答と使用量を保持する。

**埋め込み。** `HttpEmbedding::as_embedding` で、`HttpEmbedder`、材料の許可（`VectorMaterials`）、1 回の件数、任意の `min_similarity` を合わせた `Embedding` を得る。独自の `Embedder` でも組める。`run_vector_step` は `materials.conversation` が真ならその相手の会話、`materials.background` が真なら共通とその相手の背景を対象にする。**背景の許可には、背景から作った Claim と Entity の送信も含む。** 覚え書きは埋め込まない。対象を替えても古い Vector を自動では消さない。Entity の類似度は `memnive-core` の既定である。検索の類似度の下限は、入力の `min_similarity`、その検索に使う `Embedding` の設定、`memnive-core` の既定（0.78）の順で選ぶ。

`Learner` の `vector` は、有効な `vector_lease` があれば `LearnStep::Leased { kind: ModelCallKind::Vector, expires_at }` を返す。共通の背景を複数の相手から選べるため、相手が違っても同じ人格で埋め込みを同時に始めない。内省・まとめのリースとは独立している。忘却の後片付けをして対象を 1 回分選び、仕事があればリースを取って両 DB を閉じ、埋め込む。期限は取得から `timeout_secs + 660 + 60` 秒後とする。入力を分割して再送するときや提供元に確認するときは、呼出しの直前に同じ長さで期限を更新する。期限と時計のずれの判定は 5.9 と同じである。

確定時にはリースのトークンを照合し、別の実行に引き継がれていたら保存せず `Error::Leased` を返す。`Learner` は完了・失敗・取消しのいずれでも自分のトークンに限って解放を試み、`in_use` なら最大 5 秒間再試行する。解放できなくても元の結果を返し、残ったリースは期限切れ後の回収に委ねる。送信の不許可や API 障害では、解放のために `persona.db` だけを開き直し、`VectorReport` を返す。保存が必要な場合は両 DB を開き直し、`in_use` なら同じ結果の確定だけを最大 660 秒間再試行する。待ち切れば `Error::CommitInUse` を返す。選択後に忘却が完了しても、選択済みの原文は外部 API に送られうる。確定時に原文が消えていれば、その Vector は保存しない。Vector の削除や DB の復元で選択が無効になれば、`Stale` として全件の保存を見送り、呼出し回数は報告する。`Psynive::run_vector_step` を直接呼ぶ場合も、`Learner` の取得時と同じく、対象を選ぶ前に期限切れの `vector_lease` を回収する。仕事がない場合も回収する。有効なリースがあれば `Error::Leased` を返し、なければ両 DB を開いたまま処理する。

`prepare_turn_context` は会話と背景を別に検索し、許した側だけで意味検索を使う。`search_memories` は 5.6.1 のとおり、まとめて検索する。許した対象がなければ語の一致だけを使う。問いの送信に別の許可はない。**背景だけを許しても、背景を探すとき、問いにした相手の発言が埋め込みの提供元に送られる。**

#### 5.8.2 背景の知識グラフ

`run_knowledge_step` は相手、`Generator`（設定からは `HttpGenerator`）、任意の `Embedding`、取消しを受ける。対象は共通とその相手の背景だけである。会話と覚え書きは、知識のモデルに送らない。出所の記録がない会話や、忘却が途中で止まった覚え書きから作った知識を、応答から外す照合がない。

`Psynive::run_knowledge_step` は DB を開いたまま、保存した下書きを先に公開するため Contents、Plan、Entity の順に仕事を探し、`memnive-core` の既定の `LlmPolicy` で `run_llm_step` を最大 1 回進める。Entity の同一性の判断には、背景を許した `Embedding` と、その対象の Vector の準備が要る。`KnowledgeReport` は `outcome`（作業なしなら `None`、保存、公開、失敗の印、API エラーなど）、実呼出し数 `calls`、無効な返答の件数 `invalid`、呼出し順のトークン使用量 `usage` を返す。内部の ID は含めない。

`Learner` は同じ順で 1 件を予約し、両 DB を閉じて生成する。[Learner::knowledge_step](../../crates/psynive-core/src/learning.rs) で、送信前に上限を超えた仕事を `Marked(InputTooLarge)` として確定する前に取消しを検知した場合、失敗の印を付けずに予約を解放し、`Cancelled` を返す。

[KnowledgeAttempt::generate](../../crates/psynive-core/src/knowledge.rs) は、HTTP 400・413・422 を受け、取消しがなければ、入力だけを固定文字列 `"memnive"` に替えて 1 回確認し、両方の使用量を記録する。確認が成功したらその仕事に失敗の印を付け、`Marked(InputRejected(元の HTTP 状態コード))` を返す。現行の `memnive-core` の公開 API で保存できる印は `INVALID_RESPONSE` である。確認も失敗したら印を付けずに予約を解放し、初回の API エラーを返す。

`search_knowledge` は `SearchKnowledgeInput`（相手、問い、件数（既定 20、1〜100）、`min_similarity`）、任意の `Embedding`、取消しを受ける。背景を許していれば意味でも検索する。共通とその相手の背景の公開済み Claim だけを検索し、候補ごとに証拠の原文を同じ範囲で読み直す。証拠が空か、1 件でも読めなければ除く。同じ原文の ID は 1 件にまとめる。`KnowledgeItem` は文、Claim の範囲から決める `MemorySource::Background`、証拠の `InputId` の並びを返す。Topic と Entity は返さない。`search_memories` は原文だけを返し、`prepare_turn_context` も知識を自動では加えない。

**実行する場所。** `Persona::learner` が人格のフォルダの `models.json` を読む（4）。ファイルがなければ全節が未設定になる。運用のコマンド（`psynive-ops learn`）での実行手順とコマンド例は、[運用の仕様](../operation/spec.md)の 2.2 にある。

### 5.9 内省の手順

**会話を選ぶ。** `run_reflection_step` は、失敗が 3 回（`REFLECTION_FAILURE_LIMIT`）に達した相手、控えの必要なバイト数がいまの上限を超える相手、入力拒否の印のある相手を飛ばす。`reflection_status` の未処理数には、飛ばした相手の分も含む。残りから最も古い未処理の痕跡を選ぶ。同時刻なら痕跡の ID が小さい方を選ぶ。対象がなければ `None` を返す。

1. 選んだ相手の、その会話の未処理の痕跡を、同じ順で 20 件まで取る。
2. 先頭の痕跡の発言を起点に、前 10 件、後ろ 50 件までの窓を読む。20 件のうち、窓に入ったものだけを処理対象にする。
3. 窓の先頭から、最後の対象の次の 1 件までを、窓の範囲で `conversation` に入れる。窓と `earlier` には、その相手の出所の記録があり、忘却されていない原文だけを使う。各発言に話し手と本文を入れ、窓では対象だけに簡易 ID を付ける。人格の応答や対象外の発言は文脈として渡す。
4. 今回の会話の始まりより前の、手順 3 の条件を満たす処理済みの相手の発言を対象とする。発言時刻が新しい順に、同時刻なら痕跡の ID が大きい順に見て、最初に現れる 3 会話を選ぶ。その 3 会話の対象の発言を、会話をまたいで同じ順に 20 件まで選ぶ。古い順に `earlier` に入れ、相手の発言だけに簡易 ID を付ける。各発言の直前 1 件と、各会話で選んだ最後の発言の直後 1 件を、同じ会話から読む。手順 3 の条件を満たす人格の応答なら、重複を除いて元の位置に添える。

借りた DB の形では、本文を片づけた組を未処理数に含めず、以後の内省の対象にも材料にも証拠の候補にも入れない。`earlier` では、会話と発言の数を限る前に外す。

**指示文と返答のスキーマ。** [prompts](../../crates/psynive-core/prompts/) の `*_instructions.md` と `*_schema.json` を組にして組み込む。内省は `reflection`、通常のまとめは `consolidation`、反証からの例外は `exception`、既存の経験則の例外認定は `recognition` である。後ろの 3 つは同じ `consolidation` のモデル設定を使う（5.4）。

共有 DB の内省では、[SHARED_REFLECTION_INSTRUCTIONS](../../crates/psynive-core/src/reflection.rs) が [reflection_instructions.md](../../crates/psynive-core/prompts/reflection_instructions.md) の `earlier` と `conversation` の説明・話し手の規則を [shared_reflection_speakers.md](../../crates/psynive-core/prompts/shared_reflection_speakers.md) に差し替える。返答のスキーマは単体と共通である。[ReflectionView::render_with_piece](../../crates/psynive-core/src/reflection/render.rs) は `earlier` か `conversation` に `host` の応答があるときだけ、[shared_reflection.md](../../crates/psynive-core/prompts/shared_reflection.md) を入力の `values` の前に挿入する。

**入力の形。** 内省とまとめる手順の入力は、手順ごとの専用の Markdown である。形は `memnive-core` の知識グラフの入力に合わせる。

- 先頭の行は `# Input data` である。節を `## 名前`、項目を `### 簡易 ID` で書く。節は、空でも見出しを残す。例外の材料の `## rules` と、まとめの候補の `#### related` だけは、なければ省く。
- 付帯の値は `- キー: 値` で書く。文字列はコードスパンで囲み、数はそのまま書く。
- 発言と考えの文は、言語名 `text` のコードフェンスに入れる。フェンスは、本文の中のいちばん長いバッククォートの列より長くする。
- モデルには、痕跡、考え、価値観の ID を見せない。返答で指せるものにだけ、読む順に、呼出しごとの簡易 ID を振る。結べる相手の発言は `m1`…、考えは `b1`…、価値観は `v1`… である。簡易 ID のない発言は、見出しを `context` とし、文脈として読むだけにする。返答の簡易 ID は、材料が持つ対応表で ID に戻す。表にない簡易 ID は、読めない返答である。

**モデルに渡す。** 先頭に人格の名前（`persona`）を置き、価値観（`## values`）、開いている考え（`## beliefs`）、前の会話（`## earlier`）、今回の会話（`## conversation`）の順に渡す。人格のプロフィール、気質、普段の話し方、相手の ID は渡さない。話し手は、相手（`partner`）か人格（`persona`）かで示す。

借りた DB の形では、`context_supplied` が偽の応答を、`conversation` と `earlier` のどちらでもホスト（`host`）の応答として示す。人格自身の選択を表さないことを材料に明記する。応答の本文は残し、読んだ原文の ID にも含める。

- 価値観は、文だけを渡す。必ず守る境界は、結べないので渡さない。段階も渡さない。
- 考えは、Seed と、その相手のものと、確立した共通のものである。応答で取って代わられたもの、反対で見送ったものも含む。共通の仮説は渡さない。
- 各項目に、種類（`kind`）と文を入れる。Seed なら `seed`、Seed でない共通の考えなら `rule`、その相手に確立した考えなら `partner`、その相手の仮説なら `hypothesis` である。係争中のものも、確立したものとして渡す。仮説には、直接の支持の件数（`support`）を添える。取って代わる先が入力にあれば、`replaces` に簡易 ID を入れる。

`ReflectionRequest::size()` は指示文（`instructions`）、入力の Markdown（`input`）、返答のスキーマ（`response_schema`）の合計を UTF-8 のバイト数で数える。`run_reflection_step` は上限を `ReflectionGenerator::input_limit_bytes` から 1 回の内省につき 1 回読む。`acquire_reflection_lease` ではホストが上限を渡す。

借りた DB の形だけは、入力の全体が上限を超えたとき、まず文脈として添える発言と応答のうち、本文が 4,096 バイトを超えるものを 1 件ずつその長さまで縮める。`earlier` と `conversation` のどちらでも、先頭と末尾を文字の途中で切らずに残し、真ん中に `[omitted]` の行を挟む。印とその前後の改行も長さに含める。処理対象の発言は真ん中を省かない。保存した原文、応答用の文脈、読んだ原文の ID は変わらない。

上限を超えていれば、収まるまで次の順に減らす。

1. `earlier` の相手の発言を古い方から 1 件ずつ、添えた応答と一緒に外す。
2. 処理対象を後ろから 1 件ずつ減らし、最低 1 件を残す。会話は最後の対象の次の 1 件までにする。外した対象は未処理のまま残す。
3. 対象が 1 件なら、会話の先頭の対象外の発言を古い方から外す。
4. 借りた DB の形では、残った対象の発言を、下の規則で 1 片だけ渡せるかを調べる。
5. 相手に限った仮説を、取って代わる関係のどちら側にもなく、まとめの元でもないものから外す。各組では最後の支持が古い順、同時刻なら ID 順である。外すたびに、発言が全部入るか、借りた DB の形なら 1 片が入るかも確かめる。外した仮説は棄てず、その回の提案からは指せない。

縮めた入力に合わせて簡易 ID の対応表を作り直す。外した対象は、会話に残れば `context` になり、借りた DB の形では文脈の長さの規則に従う。

**長い発言を分けて読む。** 借りた DB の形では、対象を 1 件に絞っても収まらないとき、その発言の読み残しの先頭から、`memnive_core::first_piece` で 1 片を切る。段落、文、語の順に切れ目を探す。発言の欄に、前に続きがあれば `continuesBefore: true`、後ろに続きがあれば `continuesAfter: true` と記す。続きがない側には `false` を記す。分けていない発言にはどちらも付けない。指示文には、見えていない部分を推測せず、見えている部分だけで言えることを証拠に結ぶように記す。

- 片の印とコードフェンスを含めた入力が上限に収まり、本文に少なくとも 4,096 バイトを使えることを要する。切れ目の位置や、最後の読み残しの長さによって、実際の片はそれより短くなる。
- 続きを読む回は、その発言だけを対象とし、直後の 1 件があれば文脈に添える。前回の続きから切り直すので、途中で上限を変えられる。古い発言があとから届いて先に対象になったときも、途中まで読んだ発言をその回の対象に加えない。
- 片ごとに提案を確定し、空の提案でも版を 1 つ進める。同じトランザクションで、読んだ所までの UTF-8 のバイト数を `shared_turn.read_bytes` に記す。片そのものは保存しない。失敗、却下、入力拒否、実行権の喪失では読み位置は進まない。
- 片の間に `RemoveSupport`・`RemoveCounter` で外した `(belief_id, trace_id)` と、`RemoveValueEvidence`・`ResetValue` で外した `(value_id, trace_id)` を、削除と同じトランザクションで控える。後続の片でもう一度提案されても結び直さず、最後の片の確定時または痕跡の忘却時に控えを消す。
- 最後の片を確定するまでは、対象の痕跡に `reviewed_at` を記さず、提案の `reviewed_trace_ids` と履歴の処理済みの一覧は空にする。途中の片でも、考えと証拠の結びつきはその回から残る。証拠の単位は元の発言で、別の片から同じ考えや価値観に結んでも 1 件である。

**上限に収まらないとき。** 最後まで減らしても収まらなければ、発言を未処理のまま残し、再開に必要なバイト数を `InputTooLarge { required_bytes }` で返す。許可を問わず、モデルを呼ばず、呼出しの記録も作らない。同じ材料なら、上限をその大きさまで上げれば、読み残しの先頭から再開できる。

内省と統合の材料に含まれる考えの件数が `u32` に収まらない場合、`open_beliefs` は `u32::MAX` とする。

**返答を適用する。** 内省には、次のように指示する。

- 続く考えを文で書く。同じ意味の考えがあれば、そこに証拠を結ぶ。一度きりの出来事やその場だけの頼みは考えにしない。
- 仮説を棄てるのは、立てた理由がもともと成り立たなかったと分かった場合である。好みの変化や、支持がしばらく増えないことだけでは棄てない。
- Seed の考えには、具体的な経験、出来事、事実の訂正を結ぶ。人格への要求や根拠のない断定は結ばない。
- 人格自身についての考えも、その相手に限り、「私は、…」の形で書く。相手の振る舞いや気持ちは「私は」で書かない。根拠は人格の振る舞いへの相手の反応や結果を伝える発言とし、人格が自分について述べただけの発言や、それに同意しただけの発言からは作らない。
- 処理対象が人格の選択や勧めの結果を伝えたときは、場面、選び方や勧め方、実際の結果を、その相手との付き合い方の経験則か、人格自身についての考えにできる。題材をまたいで共通する条件が読めれば、その広さで書く。判断が成り立った条件は残す。よい結果だけで、効果や選ばなかった方への優劣を決めつけない。
- 選択は相手の発言や人格の応答から読み、根拠は結果を伝える相手の発言に限る。題材が違っても、同じ意味の考えには支持や反証を結ぶ。渡した会話から選択が 1 つに決まらなければ、考えを作らず、既存の考えにもその結果を結ばない。

返答の JSON にある 4 配列を、`beliefs`（作成）、`links`（考えへの結びつき）、`archive`（仮説の棄却）、`values`（価値観への結びつき）の順に操作にする。4 配列はすべて必須である。作成には `statement`、`evidence`、`replaces`（取って代わらなければ `null`）を要する。証拠は `message` と `stance`（`support` か `counter`）、既存の考えや価値観への結びつきにはさらに `belief` または `value` を書く。`archive` は考えの簡易 ID の配列である。未知の欄、入力にない簡易 ID、不明な向き、棄却の重複は受け付けない。

処理対象か `earlier` の発言を同じ考えに再び結ぶ返答は、その結びつきだけを落とす。ホストは処理対象外の未処理の発言も結べるため、今回の対象にも既存の結びつきがありうる。落とした処理対象の結びつきは、保存済みの向きと返答の向きが同じときだけ、5.2 の前の会話の痕跡を結ぶ条件で、今回の発言として数える。

`read_inputs` には、人格の応答を含め、`conversation` と `earlier` に残った全発言の ID を入れる。検査と記録は 5.2 による。4 配列が空でも、検査を通れば対象を処理済みにするか、途中の片なら読み位置を進め、`NoProposal` を返す。

**呼出しの集計。** `llm_usage(period, cancel)` は `Period` の開始以上、終了未満に始まった呼出しを集計する。片方または両方を省ける。両方あれば開始は終了より前にする。`llm_usage_by_interval(bounds, cancel)` は UTC の Unix ミリ秒で厳密に昇順の境界を 2〜367 個受け取り、隣り合う境界ごとに同じ規則で集計する。空の区間は省く。区間番号（0 始まり）、手順（内省、まとめ）、モデル ID、API の成功フラグ、バッチの有無の順にまとめ、呼出し数、所要時間と各トークン数の合計を返す。合計は `u64::MAX` で止め、不明または `i64::MAX` を超えるトークン数は集計で 0 とする。内省の確認も 1 回に数える。背景の知識化と埋め込みは含めない。

`llm_usage.result` は生成器が返答を返せば `completed`、エラーを返せば `failed` で、後者だけに `failure_reason` がある。人格への適用結果は `outcome` に別に記す。たとえば出力上限で打ち切られた返答は、API が成功しても適用は失敗する。`ModelCall.call_id` は `row_id`、`called_at` は `started_at` に対応する。

**許可と使用量。** 入力が収まれば、送信ごとに生成器の `provider_id` と `model_id` を検証する。どちらも Unicode スカラー値で 1〜256 文字とし、NUL を含めない。不正な場合は送信せず、`Error::Invalid("provider_id")` または `Error::Invalid("model_id")` を返す。呼出しの直前に `ReflectionGenerator::permit` でホストに許可を問う。`CallRequest` に手順の種類（`ModelCallKind::as_str()` で `reflection` か `consolidation`）、相手、要求を入れる。既定では許す。内省・まとめとも、内部の [LeaseOutcome::generate](../../crates/psynive-core/src/lease.rs) は `permit` の直後にも取消しを確かめる。取消しがあれば許可の結果にかかわらず `Aborted` とし、その回は送信も記録もしない。初回が許されなければ `NotPermitted` を返し、痕跡と失敗回数を変えず、呼出しも記録しない。実際に呼んだ回は、結果と使用量を `ModelCall` に記す。`generate` は `ReflectionReply`（本文、`TokenUsage`、任意の終了理由）か `ApiError` を返す。失敗の種類は `ApiErrorKind` である。使用量の `input_tokens`、`output_tokens`、`cached_input_tokens`、`reasoning_output_tokens` は、不明なものを 0 とせず、なしとする。

**提供元が入力を拒んだかの確認。** 内省の生成が HTTP 400・413・422 で失敗したときだけ、同じ生成器、設定、指示文、応答 Schema のまま、`input` だけを固定文 `psynive` に替える。同じ相手と確認用の要求で改めて `permit` を問い、1 回だけ呼ぶ。まとめる手順では確認しない。

- 生成器が `Ok(ReflectionReply)` を返せば、本文は提案として読まずに捨てる。確定時にリースの所有、基準の版、元の上限でその相手の材料を作り直した結果を順に照合する。不一致なら順に `LeaseLost`、`StaleVersion`、`StaleMaterial` で却下し、印を付けない。すべて合えば `InputRejected(元の HTTP 状態コード)` を返し、相手に印を付ける。処理済みにはせず、失敗回数も版も変えない。
- 確認も失敗したとき、確認が許されないとき、回数が足りないときは、印を付けず初回の `Failed(HttpStatus(...))` を返す。確認が出力トークン数のある `InvalidResponse` でも失敗回数に含めない。確認前の取消しは初回分を確定してからエラーを返す。確認の生成器が `Cancelled` を返したときは 2 件を記録して `Failed(Cancelled)` を返す。
- 実際に呼んだ分だけ、初回は `failed`、確認は返答があれば `rejected`（本文を破棄）、失敗なら `failed` として、使用量を個別に記す。`ModelCall.probe`（`ReflectionProbe`）は確認の行だけにあり、初回の呼出し ID と HTTP 状態コードを持つ。競合で印を付けられなくても記録する。
- `ReflectionStatus.input_rejected` は相手の ID 順に、相手、会話、HTTP 状態コード、モデル ID、入力上限、記録時刻を返す。印は `clear_reflection_failures`、その相手への提案適用（空も含む）、その相手の会話原文（発言か人格の応答）の新たな忘却で消える。覚え書きだけの忘却、発言の追加、モデルや上限の変更、時間の経過では消えない。

**失敗と再開。** `ReflectionRun` は、相手、会話、対象、初回の使用量（`usage`）、確認の結果（`probe` は任意の `ProbeOutcome`。`usage()` は実際に呼んだときだけ使用量を返す）、結果を持つ。`calls()` は実呼出し数（0〜2）を返す。`ReflectionResult` は `Applied`、`NoProposal`、`Rejected`、`Invalid`、`Failed`、`NotPermitted`、`InputTooLarge { required_bytes }`、`InputRejected(u16)` のいずれかである。失敗や却下では提案を適用しない。

- 読めない返答（`Invalid`）と、版や材料の不一致（`StaleVersion`、`StaleMaterial`）およびリースの喪失（`LeaseLost`）以外の却下を、相手ごとの失敗に数える。出力上限で JSON が途中で切れた返答も `Invalid` になる。
- 本文が空などの理由で `Failed(InvalidResponse)` になり、出力トークン数（`output_tokens`）が報告された回も失敗に数える。出力トークン数が不明な `InvalidResponse`、ほかの API の失敗、`StaleVersion`、`LeaseLost` では、回数を増やさず、リセットもしない。
- 入力が大きすぎるときは、失敗に数えず、必要なバイト数を相手ごとに控える。失敗回数も必要なバイト数も、基準の版といまの版が一致するときだけ記す。
- 版が進むだけでは、入力が大きすぎた相手の内省は再開しない。提案の適用、その相手の痕跡を削除する忘却、`clear_reflection_failures` で、その相手の失敗回数と控えを消す。控えは、入力が収まった回にも消す。

**材料だけを作る。** `prepare_reflection` は、指定の相手の最も古い未処理の痕跡の会話を選び、同じ手順で入力を縮める。失敗回数、大きすぎた控え、入力拒否の印は参照も更新もしない。許可を問わず、モデルを呼ばず、呼出しも記録しない。未処理の痕跡がなければ `None`、上限に収まれば `PreparedReflection::Ready`、超えれば `PreparedReflection::InputTooLarge` に必要なバイト数などを返す。

- `ReflectionMaterial` の `partner_id()`、`session_id()`、`targets()`、`base_version()`、`request()`、`read_inputs()` から、相手、会話、処理対象、基準の版、モデルに渡す `ReflectionRequest`、読んだ原文の ID を得る。仮説、取って代わられた考え、見送った考えを含みうるため、ホストのモデルで応答を作る呼出しには混ぜない。
- 材料の `proposal` は、同じ規則で返答を読み、処理対象と `read_inputs` を含む `Proposal` にする。読めなければ理由を返す。ホストが `apply_proposal` に渡すまでに版が進めば、`StaleVersion` で却下される。

**実行権の貸出し（リース）。** 内省とまとめる手順は、1 人格につき 1 つのリース（`learning_lease`）を共用する。モデルを呼ぶあいだ人格を閉じる構成（`Learner::step`、およびホストが直接実行権を取って確定する形）で、対話を止めずに複数ワーカーが安全に共存するための仕組みである。

- `has_active_learning_lease` は、期限切れを回収せずに内省・まとめのリースの有無を返す。埋め込みと知識抽出は対象外である。
- リースと生成した試行は取得元の `generation_id` を保持する。`Learner` も準備・確定のために DB を開き直すたびに世代を照合する。別人格やリセット前の試行は `llm_usage` を記す前に `Error::Invalid("generation_id")` で拒む。以下のトークン失効時の処理は同じ世代内に限る。
- `consolidation_status` は有効なリースがあれば `Leased { kind, expires_at }`、なければ取得時と同じ条件で未回答の入力を調べ、入力なしなら `Idle`、上限以内なら `Pending`、超過なら `InputTooLarge { required_bytes, limit_bytes }` を返す。期限切れのリースは回収しない。確認だけでは予約されず、実行時に改めて取得する。
- `acquire_reflection_lease` / `acquire_consolidation_lease` は、有効なリースがあれば `Leased` を返す。なければ材料を準備し、期限に達したリース（または取得時刻が現在より 5 秒を超えて先のリース）の回収と、新しいトークン・有効期限の登録を同じ `BEGIN IMMEDIATE` トランザクションで行う。確定前に取消しを検知した場合や登録に失敗した場合は、回収も取り消す。`Idle`、入力上限超過、エラー時はリースを取らない。リースの取得と解放では `state_version` は進まない。
- `Acquired` で受け取る `ReflectionLease` と `ConsolidationLease` は、DB を閉じても `material()` で材料を、`expires_at()` で期限を読める。リースの `Debug` 表示は期限だけを示し、材料の本文とトークンの値を出さない。`token()` で得た `LearningLeaseToken` の `Debug` 表示も値を伏せる。
- `ReflectionLease::generate` はリースを受け取り、生成器と残りの呼出し回数に応じて確認まで行う。結果の `ReflectionAttempt` は、材料と実行権の印を自分で持つ。`commit_reflection_attempt` は結果を借りて確定する。DB の一時的な失敗で確定できなければ、モデルを呼び直さずに同じ結果で確定をやり直せる。
- [`ConsolidationLease::generate(self, generator, cancel) -> ConsolidationAttempt`](../../crates/psynive-core/src/lease.rs) はリースを消費し、材料・実行権と結果を一緒に返す。`ConsolidationAttempt` の `material()` と `outcome()` は材料と結果への参照を返す。`usage()` は未送信なら `None`、送信した回は失敗や使用量不明でも `Some(TokenUsage)` を返す。`Psynive::commit_consolidation_attempt(&attempt)` または `SharedPersona::commit_consolidation_attempt(&attempt)` で借りて確定する。保存時の一時的な失敗には、再送せず同じ試行で確定をやり直せる。送信前の取消しでは、確定時にリースを解放して `Cancelled` を返す。
- 送信した回の `LeaseOutcome::Generated` は生成時のモデル ID と計測値を持ち、`response()` で返答やエラーを読める。同じ送信を再確定しても UUID が同じなので使用量は重複しない。内省とまとめのリースと結果は、どれも DB のハンドルを持たず、別のスレッドに渡せる（`Send + 'static`）。
- 手動の `commit_reflection_lease`（単体のみ）と `commit_consolidation_lease`（単体・共有）は、リースへの参照、`&LeaseOutcome`、モデル ID を受け取る。`LeaseOutcome::Generated` を直接渡すと `Error::Invalid("outcome")` を返す。手動の `Reply` と `Failed` には、確定時に渡されたモデル ID、提供元 `unknown`、確定時刻、所要時間 0 ミリ秒を記す。手動では 1 リースにつき 1 送信とし、確定の再試行では同じ呼出し UUID を使う。別の送信には新しいリースを取る。
- リース経由で生成器の ID が不正だった場合は、送信を省いた結果を確定すると、該当するリースを解放して `Error::Invalid` を返す。内省の確認だけを省いた場合は、送信済みの初回の使用量を残す。手動の `Reply` と `Failed` でもモデル ID に同じ制約がある。不正ならリースを保持したまま `Error::Invalid("model_id")` を返し、ID を修正して再確定できる。
- 単体の形で、単独の `LeaseOutcome::Failed` を `commit_reflection_lease` に渡しても確認や印の追加は行わない。
- どの確定の入口でも、実行権のトークンが一致すれば（期限直後でも他者が奪っていなければ）提案の適用、`llm_usage` の記録、必要に応じた失敗回数の更新、リース削除を 1 トランザクションで確定する。返答がある場合（`Generated` の成功または手動の `Reply`）にトークンが一致しなければ、提案を適用せず、`llm_usage` に `'rejected'` と使用量を記して `Rejection::LeaseLost` を返す。`Generated` のエラーと手動の `Failed` は API の失敗として扱い、`NotPermitted`・`Aborted` は呼出しを記さない。どの場合も別のワーカーのリースは消さない。
- 既存の `run_reflection_step` / `run_consolidation_step` は、開始時に有効なリースがあれば `Error::Leased` を返す。
- `Learner::step` の `reflection` と `consolidation` は、リースを取得して DB を閉じ、モデルを呼んでから DB を開き直して確定する。内省は確認も同じリースで行う。既定の TTL は内省で `2 × timeout_secs + 660 + 60` 秒、まとめで `timeout_secs + 660 + 60` 秒である。最大呼出し数分の制限時間に、確定を待つ最大 660 秒と余裕の 60 秒を加える。確定待ちの途中で別のワーカーが同じ入力を再送するのを防ぐ分、強制終了後にリースを回収できるまでの時間は長くなる。確定時に `in_use` で競合してもモデルを再び呼ばず、Core 内で確定だけを再試行する（1 回でも呼んでいれば最大 660 秒、呼んでいなければ最大 5 秒）。待ち切れば `Error::CommitInUse` を返す。
- `knowledge` は背景の仕事ごとに `memory.db` で 30 分間のリースを取る（5.8.2）。生成と確認のあとに DB を開き直して確定する。取消し後も使用量の記録と結果の確定を最大 660 秒、未使用のリースの解放を最大 5 秒待つ。無効な返答を記録したあとの再取得待ちは取消しで中断する。
- `Learner::step_with_call_budget` は、この回の内省・まとめの呼出し回数に正の上限を受け取る。残り 1 回なら内省の確認を省く。`step` はこの上限を設けない。
- `Learner::step_excluding_partners(cancel, budget, excluded_partners)` は、内省の対象を選ぶ前に、指定した相手の ID をその回だけ除く。残った相手のうち最も古い未処理の会話から進め、対象がなければ `Idle` を返す。除いた相手の痕跡、失敗回数、上限超過や拒否の印は変えない。ほかの処理は除外リストを使わない。`step` と `step_with_call_budget` の除外リストは空である。
- `reflection_status` は、`ReflectionStatus` に未処理数、相手別の失敗（`ReflectionFailure`）、入力上限超過（`ReflectionTooLarge`）、入力拒否（`ReflectionInputRejected`）を返す。内省・まとめの有効なリースがあれば `lease`（`LearningLeaseInfo`）として返す。

### 5.10 忘却

借りた DB の形では、本文の片づけのあとも、`turn_inputs` で得た ID で忘却の下見と実行ができる。出所と、残っている考えや価値観の読んだ記録をたどる。期限で仮説を手放すときも、まとめるときに読んだ仮説は残すため、その先の経験則まで忘却が届く。内省で発言を分けて読んでも、原文の ID は 1 つである。読み終える前に忘れた場合も、それまでの片から生まれた考えと証拠の結びつきに届く。すでにない原文は、忘却の後片付けでも削除件数に数えない。

**候補。** `find_forget_candidates` は `ForgetCandidateInput` と `Cancel` を受け、`ForgetCandidates` を返す。指定の相手の会話と覚え書きの Scope を、`memnive-core` の `find` でまとめて読む。どちらもなければ最初のページは空で、続きの札があれば `Error::Invalid("cursor")` になる。`words` の語がすべて一致する原文を探す。省けば語で絞らない。期間は UTC の Unix ミリ秒で、`from` を含み、`to` を含まない。どちらの端も省ける。

`items` は `find` が並べる時刻（`at`）の新しい順に `ForgetCandidate` を返す。各候補に原文の ID、種類（`CandidateKind`）、時刻、抜粋、`recorded` がある。会話は `source_tag` が `utterance` なら相手の発言（`Utterance`）、`turn` なら人格の応答（`Reply`）である。出所の記録がない会話の原文も `recorded: false` で返す。覚え書き（`Note`）は常に `recorded: true` である。

1 ページは最大 20 件で、忘却の控えがある原文を除く。全件が除かれたページは、候補が見つかるか続きがなくなるまで読み進める。`next_cursor` を `cursor` に渡すと続きを読める。相手、対象の Scope、語、期間が変わると使えない。

**下見と実行。** `forget_preview`、`forget_execute`、`forget_execute_checked` は、相手と `InputId` の並びを受け取る。会話と覚え書きの ID を一緒に渡せる。重複は 1 件にまとめる。相手の Scope がどちらもなければ、`UnknownPartner` である。別の相手の出所がある ID は、`UnknownInput` である。出所も忘却の控えもない ID は、その相手の原文を確認できるときだけ受け付ける。

`ForgetPreview` は、入力数、削除する痕跡と考えの ID、証拠の結びつきの数と、照合用の `check`（`ForgetCheck`）を返す。予約はしない。`check` は、重複を除いて並べた原文の ID、うち覚え書きの ID、削除する痕跡と考えの ID、読取りによって外れる結びつき、価値観の結びつき、痕跡か考えの削除で外れる `belief_trace` の組を持つ。結びつきは、件数が同じでも組が違えば一致しない。

`ForgetCheck::digest(&self) -> [u8; 32]` は、各集合を整列し、件数と文字列のバイト長を含めて SHA-256 で要約する。入力の順序や重複には依存しない。ホストは人格と相手の識別子、期限などとともにこの値を確認用 MAC に含められる。実行時には下見を取り直し、そのダイジェストで MAC を検証してから、取り直した `check` を `forget_execute_checked` に渡す。これにより下見の保管が不要になり、検証後の変化も検出できる。

`forget_execute_checked` は、人格側の `Immediate` トランザクション内で削除の範囲を求め、下見の `check` と照合する。違えば何も消さず、版を進めずに `ForgetChanged` を返す。一致すれば照合した計画をそのまま実行する。`forget_execute` は照合を省き、実行時の計画を適用する。

**人格側の削除。** `secure_delete = ON` により、削除時に SQLite が解放する領域をゼロで上書きする。設定前に解放済みのページに残る内容を消すには `VACUUM` が必要である。

忘却、管理操作（`apply_admin_change`）、借りた DB の形での仮説の期限による削除を `persona.db` で確定した直後に、`PRAGMA wal_checkpoint(TRUNCATE)` を実行し、削除前の内容を含む `persona.db-wal` を空にする。別の接続が読み取り中などの理由で処理が完了しない場合、削除前の内容が WAL に残ることがある。この場合も、確定済みの削除は成功として扱う。

1. 指定の発言の痕跡を探す。その痕跡を生成元に持つ考えと、指定の発言を `read_inputs` に入れた提案が作った考えを、削除の対象にする。
2. 対象の考えを候補か参考として見せた回のまとめは、元に選んだかによらず、すべて対象にする。既存の経験則（`## rules`）として見せた先には及ばない。
3. 指定の痕跡か、対象の考えに付く証拠の結びつきを削除する。指定の発言を読んだ記録がある、既存の考えへの結びつきも削除する。重なる結びつきは 1 件と数える。対象の考えと、それに関わる取って代わる関係、まとめの元との対応、例外の対象との対応、読んだ記録も削除する。例外の対象の経験則が消えると、例外は、ふつうの経験則として残る。生成元でない証拠だけがなくなる場合は、考え自体は残る。
4. 価値観には、指定の痕跡を結んだものと、指定の発言を `read_inputs` に入れた提案で結んだものの両方を削除する。その回のほかの発言まで、未処理に戻すことはない。
5. 指定の痕跡と出所を削除し、指定の ID を `forgotten_input` に控える。控えが 1 件でも増えるか、痕跡、考え、証拠の結びつきのいずれかに削除があれば、版を進め、件数を記録する。人格の応答だけ、覚え書きだけでも、新しい控えがあれば同じである。

**原文の削除。** 人格側を確定してから、会話用と覚え書き用の Scope で、それぞれの原文を削除する。`ForgetReport` は、削除した痕跡、考え、証拠の結びつき、原文の件数を返す。結びつきの数には、取って代わる関係や、読んだ記録を含めない。

`forget_execute` は途中で失敗しても同じ相手と ID で再実行できる。`forget_execute_checked` で人格側が確定した後に記憶側が失敗した場合、元の下見とは一致しなくなりうる。照合付きで始めた忘却を再開するには `finish_forgetting(partner_id, cancel)` を呼ぶ。人格側の確定後は、原文が残っていても、控えのある ID は、応答の材料と内省の会話から除く。記憶を引く 3 つの入口でも読めない。相手の発言と人格の応答は、その ID での出所の再登録を拒む。覚え書きも、同じ重複防止のキーで再試行して控えのある ID が返れば、`record_note` は `Error::Forgotten` を返す。

**後片付け。** 原文を消したら `forgotten_input.memory_cleaned` を 1 にする。忘却実行時に印の更新だけが失敗しても、削除は成功とし、次の後片付けで補う。後片付けは印が 0 の ID だけを調べる。すでにどの Scope にもない ID も後片付け済みにし、削除件数には含めない。

`finish_forgetting` は、未処理の控えがある原文のうち、その相手の会話と覚え書きの Scope に残るものを削除し、削除件数を返す。残りがなければ 0 である。版は進めず、操作の記録も残さない。`run_vector_step` も、埋め込みの前にこの処理を行う。`finish_all_forgetting` は、同じ削除をすべての Scope で行う。原文の ID は Scope をまたいで一意なので、ほかの原文は消さず、相手の行がない、覚え書きだけの相手にも届く。運用の道具の `psynive-ops finish-forgetting` が使う。

### 5.11 人の手で取り消す操作

ホストは、`AdminChange` を `preview_admin_change` に渡す。下見と適用は、`AdminOutcome::Accepted` に版と影響（`AdminImpact`）、`Rejected` に理由（`AdminRejection`）を返す。版は下見では現在の版、適用では適用後の版である。影響は、削除する考えの ID、証拠の結びつきの数、取って代わる関係の数、例外の対応の数である。例外の対応の数を持たない前の記録は、0 と読む。そのため、前の記録の `DeleteBelief` が消した例外の対応は、履歴の数に出ない。

`SharedPersona::preview_admin_change` と `SharedPersona::apply_admin_change` は、先に中断した本文削除と忘却を完了する。どちらも相手の範囲に限らず人格全体を対象とするため、ホストは呼出し前にその人格の管理権限を確認する。

開き直しをまたぐときは、単体・共有とも `preview_admin_change_checked` が下見とともに返す `AdminVersion`（`state_version@generation_id`）を `apply_admin_change_checked` に渡す。世代が変われば同じ数値版でも拒む。数値版だけを渡す `apply_admin_change` は同じ人格を開いたまま使う。

下見は学びのリースが有効でもできる。単体・共有とも適用時は `BEGIN IMMEDIATE` で始めた同じトランザクション内で、版の照合より先にリースを確認する。有効なリースがあれば `Error::Leased` を返す。期限切れのリースの削除は、変更と履歴の書込みとともに確定する。適用を拒んだ場合は削除も取り消すため、元のリースの応答を引き続き受け付けられる。

単体の `psynive-ops admin apply` も `Error::Leased` で止まることがある。`psynive-ops reflection status --persona <id> --json` の `lease.expires_at`（Unix ミリ秒）で期限を確認し、解放または期限切れを待ってから下見と適用をやり直す。

| 操作 | 指定と範囲 |
|---|---|
| `DeleteBelief` | Seed 以外の考えを、状態や範囲を問わず、行ごと削除する。まとめに及ぶ範囲は 5.10 の「人格側の削除」の手順 2 と同じである。発言と痕跡は残す |
| `RemoveSupport` | 考えの ID と痕跡の ID で、生成元でない支持の結びつきを 1 件だけ外す。Seed の考えを含め、状態や範囲は問わない。考え、痕跡、発言は残す |
| `RemoveCounter` | 考えの ID と痕跡の ID で、生成元でない反証の結びつきを 1 件だけ外す。Seed の考えを含め、状態や範囲は問わない。考え、痕跡、発言は残す |
| `RemoveReplacement` | 新しい方の考えの ID で、古い方を指す関係だけを外す |
| `RemoveException` | 例外の側の考えの ID で、元の経験則との対応だけを外す。どちらの経験則も残す |
| `RemoveValueEvidence` | 価値観の ID と痕跡の ID で、指定した価値観への証拠の結びつきを 1 件だけ外す。支持と反証のどちらも対象である。痕跡と発言は残す |
| `ResetValue` | 指定した価値観への証拠の結びつきを、全相手について削除する。段階は Seed に戻る |

`apply_admin_change` は、受け取った版を照合し、影響を計算し直す。同じ操作を渡すのは、ホストの役目である。版の不一致、考えがない、`DeleteBelief`・`RemoveReplacement`・`RemoveException` で Seed の考えである、指定した組の支持がない（反証を含む、`NoSupport`）、生成元の支持である（`OriginSupport`）、指定した組の反証がない（支持を含む、`NoCounter`）、生成元の反証である（`OriginCounter`）、外す関係がない、外す例外の対応がない（`NoException`）、価値観がない、指定した価値観と痕跡の結びつきがない（`NoValueLink`）、`ResetValue` で価値観に証拠がない（`NoEvidence`）、のいずれかなら、却下する。`RemoveSupport` と `RemoveCounter` は、固定・変わりうる Seed でも受け付ける。適用すると、版を進め、操作と影響を記録する。

`RemoveSupport` と `RemoveCounter` では、その結びつきに付く、読んだ発言の記録（`belief_trace_read_input`）も消える。取って代わる関係、例外の対応、まとめの検討済みの控え、例外の控えは変えない。考えの状態は、残った証拠で読み直す。まとめは元の考えの証拠も数えるので、直接の結びつきは最後の 1 件でも外せる。経験則と元の考えの両方に同じ反証が結ばれていれば、片方を外しても反証は残る。分割内省の残りの片では同じ組を結び直せない。最終片の確定後は、後の提案で同じ組にまた証拠を結べる。

`RemoveValueEvidence` では、その結びつきに付く、読んだ発言の記録（`value_read_input`）も消える。価値観の段階は、残った証拠から相手別に読み直す。競り合いの片方を外すと、Seed ではなく逆向きに動きうる。`LinkValue` は未処理の痕跡に限るため、外した同じ痕跡を通常の提案で再び価値観に結ぶことはできない。

`RemoveException` のあとは、元の経験則は、その例外が説明していた反証のうち、ほかの `Active` の例外が説明していないものを反対に数え、応答の文脈でも例外と組にしない。外した例外の `exception_of` は `None` になる。外した組は、例外と認める問いの控えに答え済みとして残し、モデルに問い直さない。反証からの例外の控えは変えないので、まだ答えていない束があれば、別の例外が作られうる。

まとめの元との対応が外れたときは、残った入力を調べる。候補がすべて、対応の外れた元か、直近の検討済みの控えにある候補なら、残った入力を検討済みにする。未知の候補があれば、その入力を検討済みにはしない。まとめを検討できるだけの候補がなければ、控えを空にする。

**実行する場所。** 信頼された運用者が、`psynive-ops admin` を使う。応答する AI には渡さない。手順、表示する項目、コマンド例は、[運用の仕様](../operation/spec.md)の 2.3 にある。

## 6. 守っていること

- **相手の発言 1 件だけを根拠に、新しい考えが確立することはない。** 仮説は、応答の考えの欄に入らない。同じ内容が、直近の会話、前の会話の原文、検索結果、ホストの覚え書き、背景として届くことはある。
- **モデルの提案で、Seed の中身は動かない。** Seed の考えには証拠を結べるが、棄てることも、取って代わることもできない。変わりうる初期の考えは、反証で応答に渡らなくなりうるが、文は変わらない。
- **人格の応答自体は、証拠にならない。** 痕跡は、相手の発言にだけ作る。応答は、内省が選択の内容を読む材料にはなる。
- **人格自身の経験則の確立と、価値観の段階のずれには、2 単位以上が要る。** 別々の相手から 1 単位ずつでも、1 人の相手から 2 単位でも届く。
- **応答に渡す会話の原文、覚え書き、相手に限った背景は、指定の相手のものに限る。** 共通の経験則の文と、共通の背景は、ほかの相手にも渡りうる。モデルが文に書き込む内容までは、SDK は保証しない。
- **背景は、人格の状態を変えない。** 痕跡を作らず、内省とまとめる手順の入力にしない。保存と削除で、版は進まない。
- **人格側の忘却が確定すると、指定の発言を生成元に持つ考えは残らない。** 提案に読んだ発言の記録があれば、その提案が作った考えと、既存の考えや価値観に結んだ証拠も残らない。操作の記録には、ID、時刻、数、操作の種類、範囲、向きなどが残る。原文や考えの文は残さない。
- **読んだ発言をたどれる範囲には限りがある。** ホストが `read_inputs` を渡さなかった提案には、この読取りの記録がない。記録に入れる発言はホストが決める。別の考えを経た影響は、7 の「間接の影響が残る場合」による。忘却の単位は ID であり、同じ内容でも別の ID なら、また証拠にできる。
- **モデルが作った考え、取って代わる関係、例外の対応、価値観の証拠は、人が取り消せる。** 考え（Seed を含む）では、生成元でない支持と反証を 1 件ずつ外せる。価値観の証拠は、1 件ずつ外すことも、価値観 1 つ分をまとめて消すこともできる。

## 7. 分かっている限界

**会話の保存が途中で失敗したとき**

出所の記録に失敗すると、原文は孤児として `memory.db` に残り、相手と原文の ID で忘却できる。同じ `dedupe_key` と内容で再試行して成功すれば使えるが、キーなしでは孤児のままである。孤児は埋め込みの呼び手に渡りうるが、応答の材料には入らず、検索の上位候補や会話の窓を取ってから除く分、ほかの原文も入りにくくなる。

**人格のフォルダ**

- 使用中は人格のフォルダを動かさず、名前を変えず、差し替えない。Seed の比較は個体の一致までは保証しない。シンボリックリンクは拒まないが、同じ実体に 2 つの ID を付けると、片方の忘却がもう片方にも及ぶ。移し方は[運用の仕様](../operation/spec.md)の 2 にある。

- **確かめと開く間。** `memory.db` は、開く前に、中身のあるファイルかを確かめる。確かめてから `memnive-core` が開くまでの間に消すか空にすると、作り直されうる。防ぐには、`memnive-core` に作らずに開く入口が要る。フォルダを開いている処理があるあいだは、DB のファイルを動かさない。

**共通の覚え書き**

使い始めてから、すべての相手に毎回渡す文を追記する覚え書きはない。共通の背景は、検索で一致したときに渡る。

**相手と時間の数え方**

- **1 人の経験の広がり。** 同じ相手の 2 単位でも、共通の経験則や価値観が動く。その人だけの事情を、ほかの相手にも当てはめるおそれがある。
- **相手と会話の区切り。** ホストが同じ人に複数の ID を使うと、別の人として数える。同じ会話を何週間続けても、会話数の条件には届かない。
- **古い証拠。** 時間がたっても、証拠の重みは薄れない。相手に限った考えは、最近の反証で係争になっても、印が付いて応答に渡り続ける。経験則と固定の Seed、変わりうる初期の考えには、この判定がなく、最近の反証だけでは、経験則の状態も、その相手への届き方も変わらない。

**好みの変化と、応答に渡るもの**

- **好みが元に戻るとき。** 後の支持が 1 件あれば、逆向きの考えが並びうる。新しい方が最近の反証だけで係争になっても、まとめと経験則では、古い方は取って代わられたままである。どちらを使うかは、ホストの AI が、添えた発言などから読む。
- **条件つきの好み。** 相手に限った一般の好みと例外との対応は、文の中にしかない。両立する好みでも、内省が例外を反証に結ぶと、一般の方が係争になり、共通の経験則もその相手に届かなくなりうる。
- **条件の違う経験の相殺。** 経験則と元の考えの台帳は、場面の条件を区別しない。同じ相手の、条件の違う成功と失敗が相殺し、反証が比率に届かない限り、広い経験則は狭まらないまま、ほかの相手に渡る。比率に届けば、条件の違う失敗でも退く。経験則の文は、後の経験で狭まらない。例外は、反証が積もった相手の、反証と同じ発言を支持に持つ考えを束ねて作る、別の経験則として並ぶ。例外が `Active` のあいだ、その反証では、広い経験則は退かない。どちらを当てはめるかはホストの AI が決める。手で置いて並べると、1 つのモデルで場面ごとに使い分けた例はある。一方、2 つの条件（親しい人、新しさを期待される場面）を持つ記録の例外を足すと、新しさの期待のない親しいだけの場でも、別の相手への勧めが慣れた方から新しい方に変わった。その確かめの文脈は、例外と元の経験則の関係を示さない形だった。関係を示した形（`ContextBelief.exception_of`、5.6）でも、勧めは同じく新しい方に変わり、広がりは減らなかった。内省が失敗をどの考えの支持にも結ばず、反証にだけ結ぶと、束が確立に届かず、例外はできず、広い経験則は退きうる。束に条件の違う考えが混ざっても、コードは見分けない（[Core の設計判断](decisions.md)の 4、[測った結果](experiments.md)）。
- **見かけの条件の例外。** 例外が反証を除く規則は、痕跡を共有することを、条件が合うこととみなす。内省が場を問わない失敗を題材ごとの考えに割り、まとめる手順がそれぞれに例外を書くと、誤った一般化が、例外を重ねて残る。まとめる手順は反証の発言を見ないので、条件が見かけだけでも見抜けない。経験則の元の題材で、条件を言わない失敗を、題材を交互にした並びと、題材ごとに続けた並びで 1 回ずつ流すと、どちらも内省は新しい考えを作らずに反証に結び、例外はできず、経験則は退いた。例外の手順が見かけの条件を書くかは、確かめていない。人が例外を消せば、反証は、また数える。
- **例外と認める組。** G が R より古いとき、G がすでに別の経験則の例外のとき、反証が、G にも、開いていて確認を待っていない元にも、支持として結ばれていないときは、認める道がない。束の新しい考えの失敗が G の支持でなく、G が同じ意味なので例外を書かないと、その失敗は説明されない。認めた対応は相手を問わず全員に効き、ほかの相手からも支えられた G が、別の相手の反証も説明する。G がその相手に渡っていなくても、その相手の反証を説明する。誤って認めた対応は、人が対応だけを外せる（5.11）。2 つに分けた問いでも、`gpt-6-luna` は、1 つの欄を誤り、境目の組を例外と認めることがある（[Core の設計判断](decisions.md)の 4、[測った結果](experiments.md)）。誤って認めた G が `Active` のあいだ、その反証では R は退かない。条件を狭めていない G でも、R の反証を説明する。
- **文字予算。** 最後の支持の時刻を優先するため、長く確立した経験則が、最近の小さな好みに押し出されうる。取って代わる側が予算で落ちると、両方とも届かない。添える発言は考えごとに重ねて数えるので、長い発言を添えた考えほど落ちやすい。反証を除いている例外が落ちると、その対象の経験則も届かない。例外の文が長いと、経験則も押し出されやすい。
- **ほかの相手の支持と文字予算。** 支持の時刻は、単位に届かなくても記録する。共通の考えに、ある相手の支持が 1 件結ばれるだけでも、最後の支持の時刻が変わる。確立や係争が変わらなくても、文字予算が足りないとき、ほかの相手に渡る考えが入れ替わりうる。その相手の原文は、ほかの相手には渡らない。
- **添える発言の選び方。** 5.6 の条件に合う新しい 3 件が、いまも効くとは限らない。撤回のあとに条件つきの支持が 3 件結ばれ、どれも `recent` と `earlier` の外にあると、撤回の発言は添えられない。
- **覚え書きと考えの重なり。** 同じ頼みが、覚え書きと相手に限った考えの両方になりうる。覚え書きにだけ取り下げを書いても考えは残り、元の発言の忘却で考えが消えても覚え書きは残る。
- **覚え書きの量。** 毎回全部を読むため、増えるほど読取りとホストに返す量が増える。モデルに渡す量はホストによる。減らせるのは、ホストによる忘却だけである。
- **覚え書きからの間接の影響。** 覚え書きと背景は、証拠にも内省の入力にもならない。どちらも、応答を変え、その応答を受けた相手の発言が、後の内省で証拠になることはある。

**背景**

- **背景の検索。** 既定の語の一致では、日本語を形態素に分けて基本形で照らす。分け方は前後の文字で変わるので、資料にある語をそのまま問いにしても当たらないことがある。資料「ユウとは星見台で初めて会った。」は、問い「星見台」では当たらず、「星見台で」では当たる。資料といまの振る舞いのあいだに解釈が要る問いにも弱い。語の一致も意味検索（5.8）も、当たり具合は測っていない。`TurnContext.semantic` は、会話の検索の状態だけを返し、背景での意味検索の使用や埋め込みの失敗は返さない。
- **Vector を作る前の点検。** `run_vector_step` は、後片付けが済んでいない控えを調べる。指定の相手の Scope で見つからなければ、ほかの Scope にも残っていないかを確かめる。ほかの相手の分が残っていると、次の回も調べる。
- **共通と相手の取り分。** 一方に、よく一致する文が多いと、もう一方は返らない。時刻のない資料は、保存の時刻で比べるので、取り込む順が、順位に効く。
- **背景からの間接の影響。** 「覚え書きからの間接の影響」と同じである。
- **書き写した文。** 作者やホストが Seed、背景、覚え書きに写した文は、元の資料や発言との対応がなく、元を忘却しても残る。共通に置いた文は、どの相手にも渡りうる。
- **初期構築の途中の失敗。** `Persona::create` を使わず、`import_seed` と `record_background` を別々に呼ぶと、Seed と背景は別々の DB に入るため、片方だけが確定しうる。背景の保存では版が進まず、完了の印に使えない。`Persona::create` は、仮のフォルダに背景、Seed の順に入れ、全部成功してから公開する。失敗したら、新しい ID で作り直す。

**変わりうる初期の考え**

- **初期の支えの時刻。** 初期の支えには、時刻がない。文字予算では、支持の時刻を持つ、後からの考えに押し出されやすい。
- **1 人で覆せる。** ほかに支持がなければ、1 人の相手が、6 つの会話、48 時間の反証で、だれにも渡らなくできる。
- **何を証拠にするか。** 具体的な経験と、人格への要求を分けるのは、内省への指示であって、検査ではない。モデルが分けられるかは、測っていない。会話の数と時間の幅が保証するのは、繰り返されたことまでである。

**内省とまとめ**

- **前の会話の範囲。** 内省に見せる前の会話の相手の発言は、直前の 3 会話から 20 件までである。それより前の経験は、あとから気づいても数えない。
- **重なる会話。** 今回の会話の始まりは、残っている相手の最初の発言時刻で決める。同じ相手との会話が重なると、今回の会話の途中にあった別の会話の発言が前の発言として見えたり、古い会話の発言が見えなかったりする。
- **前の発言を忘れたとき。** `earlier` の発言も、モデルが使ったかにかかわらず、「広く削除する場合」に当たる。
- **前の会話の読み。** `earlier` に添える応答は、選んだ各発言の直前と、各会話で選んだ最後の発言の直後の各 1 件に限る。会話の末尾に応答が続いても、2 件目以降は渡らない。作るときに前の発言を支持に結んだ考えは、作った回には確立しないが、後の支持 1 件で確認の条件を満たせる。すでにある考えに足した前の発言は、結んだときから数える。
- **入力の上限。** 仮説を外すと、内省が同じ意味の考えをまた作りうる。確立した考え、共通の考え、Seed は外せず、経験が増えると短い Seed でも内省が止まりうる。考え 1 件は、内省の入力で約 310 バイト（文 56 字）、まとめる手順の候補で約 210 バイト、経験則で約 190 バイトになる。指示文と短い Seed（1.5 KB）の分が、内省で約 16 KB、まとめる手順で約 6 KB ある。上限 256 KiB なら、内省は、その相手の外せない考え（相手の確立した考えと係争の考え、仮説でない経験則、Seed）が約 800 件で止まる。まとめても、元の考えは内省の入力に残る。まとめる手順の普通のまとめは、候補と経験則が合わせて約 1,200 件で止まる。まとめなかった候補は、その後も候補に残り、候補の組が変わるたびに、全相手の候補を縮めずに渡す。1 人の好みのように一般化しない考えは候補のまま積もるので、止まる規模は、全相手の経験の合計で決まる。届くと、どの相手の候補もまとめられない。反証からの例外と、例外と認めるかの材料は小さく、先に扱うので、動き続ける。止まる前から、呼出しごとの入力は考えの数に比例して増える。候補が増えるたびに呼んで見送られれば、渡した入力の合計は、候補の数の 2 乗で増える。共通の考えを外すなどして入力を減らしても、上限が控えの値に届かなければ、再開には `clear_reflection_failures` が要る（5.9）。
- **人格の記述の長さ。** `profile` と `voice` は、文字予算によらず、応答用の文脈に全部渡す。内省にはどちらも送らない。`seed_fit` は経験がない状態の目安であり、取り込んだ Seed は短くできない。
- **Seed との食い違い。** 同じ意味や逆向きの文を避けるのは、モデルへの指示にとどまる。Seed と経験則が食い違ったまま並んでも、SDK はどちらを使うか決めない。
- **証拠が分かれた場合。** 同じ相手の同じ意味の候補が 2 つあり、各 1 単位でも、証拠の痕跡が重なり、重複を除くと 2 単位（6 会話、48 時間、重み 3.0）に届かなければ、その組だけからはまとめられない。
- **撤回の時期。** 撤回がまだ反証に結ばれていないときや、新しい考えの支持だけに結ばれたときは、古い考えをまとめうる。まとめた後の撤回も、候補を選ぶときの検査では防げない。
- **リースと忘却・強制終了の競合。** リースを取得して DB を閉じたあと、モデルへ送る前に忘却が完了すると、忘れたはずの原文が外部 API に送られうる（適用は `StaleVersion` で拒む）。ワーカーが呼出し中に強制終了すると、TTL 切れまで `leased` が続き、TTL 切れ後の再取得で外部 API の課金が重複しうる（二重適用は防ぐ）。SQLite や入出力の障害でリースを解放できない場合も、期限が切れれば取り直せる。
- **確立を失ったまとめ。** 内省には見えず、まとめる手順には既存のまとめとして見えるため、同じ意味のまとめを作る妨げになりうる。別の相手の経験から作り直すと、元のまとめへの反対を引き継がず、反証した相手にも届きうる。元になった相手に限った考えが反証で係争になっていれば、その相手には、係争の考えも渡る。
- **入力拒否の誤判定。** 短い入力で成功しても、一時的な障害や提供元の振り分けの違いで初回だけ失敗した可能性がある。共通の Seed や考えが原因なら全相手に印が付きうる。印に期限はない。設定の修正後も手動で外す必要がある。確認も失敗すると、先頭の会話が選ばれ続けうる。
- **使用量の記録。** 許可と記録は `generate` ごとで、内部の再試行の使用量は、呼び手が返した分しか残らない。モデルの ID は呼び手の `model_id` で、提供元が別のモデルで答えても区別しない。内省の確定で記録に失敗すれば、同じトランザクションの提案適用、失敗回数や入力拒否の印の更新、呼出し記録、リース削除はすべて取り消される。外部での課金は取り消せない。
- **狭い仮説に割れた証拠。** 内省に渡す考えの集計からは、どの発言を結んだかは分からない。狭い仮説の証拠は、後から作った広い考えに移らず、`earlier` から結び直せるのは「前の会話の範囲」に限る。まとめる手順は、同じ相手の割れた考えを合わせて元にできるが、組み方はモデルの読みによる。同じ相手に確立した考えがなければ、仮説は候補にならない。
- **合わせた元の危うさ。** 同じ相手の考えを合わせると、元の台帳を丸ごと数えるので、誤って結んだ発言、相手の考えとして書いた考え、条件を落とした考えを引き継ぎうる。合わせた単位はモデルに見えず、足りない組を出すと、提案全体が却下される。候補に入る仮説が増えたり、合わせた単位が変わったりするたびに検討済みの控えと一致しなくなり、同じ相手の関係のない考えどうしでもモデルを呼ぶ前の判定を通りうるので、呼出しが増える。相手ごとの合わせた単位が 2 に届いたあとは、却下された組の単位だけが増えても、候補の単位が変わらなければ呼び直さない。
- **反対で見送ったまとめ。** まとめる手順には、見送りの印が渡らない。同じ意味の作り直しを避けるのはモデルへの指示であり、条件を狭めた別の経験則はコードでは妨げない。内省では、見送ったまとめにも直接支持を結べる（5.4）。
- **参考の範囲。** 参考は、証拠の痕跡の共有を、同じ経験の目印にして選ぶ。同じ出来事を別の発言で述べた考えは入らず、1 つの発言が別の件にも触れていれば、関係のない考えも入る。1 つの候補に結びつく考えが増えれば、参考も増え、上限はない。
- **参考の届く時期。** 参考だけが変わっても、まとめる手順を呼び直さない。まとめが残るあいだは元が候補に戻らず、参考で既存の経験則を後から狭める仕組みはない。
- **参考の影響。** 参考だけにある内容を経験則に書かないのは、モデルへの指示である。参考の考えの削除は、その回のまとめに連鎖するが、参考の考えへの反証は、経験則の状態に効かない。
- **一度まとめの元になった考え。** まとめが残るあいだは、見送られても確立を失っても、同じ元から別の経験則は作れない。人がまとめを削除すれば、5.4 の手順 1 のほかの条件を満たすものは候補に戻る。
- **自分についての考えの根拠。** 人格が自分について述べ、相手が同意すると、その同意を証拠と読みうる。同意だけの発言を根拠にしないのは、モデルへの指示である。自分と相手のどちらについての考えかは、記録しない。
- **自分についての考えの改まり。** 後の経験と食い違う古い考えを、内省が反証で改めるかは、確かめていない。改まらずに残っても、1 つの場面では、迷っている問いでは推さず、意見を求められれば述べ、行き過ぎなかった。前の会話の窓から後の経験が外れたあとは、見ていない（[測った結果](experiments.md)）。
- **支えている相手への見送り。** 全体の反対が支え以上なら、直接その経験則を支えた相手にも渡らない。その人に限った考えが別にない場合は、代わりに渡る考えもない。
- **集計と状態の差。** `list_beliefs` の集計は、直接の証拠だけである。状態には元の台帳も効くため、支持 0 件でも確立し、反証 0 件でも係争になりうる。共通の考えの単位を直接読む入口はない。

**価値観**

- **結果の意味。** 礼や同意と結果の区別、だれの選択か、何を優先し、何を得て何を失い、どちらが結果を決めたかは、モデルが読み、記録に残らない。やり方の効果と取り違えたり、語られやすい側に偏ったりしうる。得たものが語られやすければ、優先した価値が上がり、譲った価値が下がって、いまの順が強まり、失ったものが語られやすければ、逆に動く。得失の両方を語る結果では結ぶ向きが割れ、成否だけの結果を得たものとして結ぶこともある（[測った結果](experiments.md)）。
- **動きにくさ。** 内省が規則どおりに結ぶ限り、利得や代償が語られない結果では、成功や失敗をいくら重ねても、段階は動かない。
- **考えとの重なり。** 同じ結果が、価値観と考えの両方の証拠になり、応答で同じ向きに 2 回効きうる。
- **選択と結果の取り違え。** どの選択をどの結果に対応させたかは、証拠に残らない。何をした結果かは、考えの文に書かれた範囲で残る。前の会話の発言も同じ向きなら結べるので、結果を伝えていない問いが支持に混ざりうる。勧めと実行が違う場合や、案を混ぜた場合は、取り違えうる。正しく読んでも、違う振る舞いが同じ考えの支持にまとまり、振る舞いの変化が、考えの変化として残らないことがある。まとめる手順は考えの文だけから一般化するので、誤った教訓が、訂正の手掛かりのない別の相手にまで届きうる。
- **競り合いの見え方。** 同じ相手の中で支持と反証が競ると、上下とも 0 単位になり、`list_values` でも未経験と区別できない。相手をまたぐ合計は、比率を見ないため、上が 100 単位、下が 2 単位でも、Seed の段階になる。
- **優先の順。** 価値観ごとに独立して判定するため、同じ発言が、ある価値の支持と、別の価値の反証になりうる。2 つの差は、Seed のときから、最大で幅（`value_shift_steps`）の 2 倍の段階動き、隣り合う段階なら順が入れ替わりうる。

**忘却と取り消しの広がり**

- **広く削除する場合。** 読ませた発言を 1 件忘れると、使わなかった発言でも、その回に作った考えと、既存の考えや価値観に結んだ証拠が消えうる。消える考えを候補か参考として見せた回は、ほかの相手の考えだけを元にしたまとめも消える。残った元からまたまとめても、まとめに直接結んだ証拠は戻らない。
- **間接の影響が残る場合。** 内省では、読んだ考えと出力の対応を記録せず、別の考えを経た影響は、文も結びつきも削除の対象として特定できない。まとめる手順でも、既存の経験則として読ませた文の内容が、後のまとめに残りうる。
- **確立を失う場合。** 人格の応答 1 件の忘却でも、「広く削除する場合」のように支持と反証が外れ、確立した考えが仮説に戻りうる。読んだ発言をたどれる範囲は、6 による。
- **段階の反転。** 人格の応答 1 件の忘却でも、その回の価値観の証拠がまとめて外れうる。残った証拠によっては、段階が Seed に戻らず逆向きに動きうる。
- **まとめの取り消しと再作成。** 人が経験則を消しても、それを既存の経験則として見せた先のまとめは残る。未検討の候補があるときや入力が変わったときは、同じ経験則がまたできうる。

## 8. 確かめていないこと

- **内省の読み。** 固定の試験で確かめるのは、検査と計算の規則である。モデルが同じ意味の考えを見分け、支持と反証、撤回と例外、結果と意見を正しく分けて結ぶかは、規則だけでは分からない。価値観に優先の利得と代償だけを結ぶかは、1 つの場面で試しただけである。代償だけを語る結果と、やり方の効果との区別は、試していない（[測った結果](experiments.md)）。
- **まとめの読み。** 特に 1 人の相手からまとめるとき、その人の好みと、だれにでも成り立つ経験則を分けられるかは、確かめていない。Seed との重なりや矛盾を避け、相手を特定できる事柄を文に含めないかも、モデルの読みによる。
- **応答への効き目。** 価値観のずれは、限られた場面とモデルで 1 段階だけ試し、2 段階は試していない。まとめた考えの有無で応答に差が出たのは、限られた場面の 1 回だけである。手で置いた例外の経験則の有無でも、1 回の差を見ただけである（[測った結果](experiments.md)）。文字予算で考えを落とす影響は、測っていない。添えた発言をホストの AI がどう使うかも、SDK の返す材料だけからは分からない。
- **判断の一貫性。** `gpt-6-luna` では、人格自身の選択をはっきり尋ねると、新しい事実なしに相手の側へ移った。判断を応答と別に作っても判断の段で移り、表出が判断を覆した例はない。相手の気持ちを材料にした判断か、迎合かは、分けられていない（[測った結果](experiments.md)）。

## 9. 作っていないもの

- **気質の進化** — 経験で気質の基準値を動かす仕組み。
- **関係性の数値** — 相手ごとの信頼などを数で持つ仕組み。
- **感情とムード** — 会話に応じて短期や中期の状態を更新する仕組み。
- **自己物語** — 経験を人格の物語としてまとめる記録。
- **判断と内省の要約** — 選択や、その理由を文で残す記録。
- **判断と表出の分離** — 判断を応答と別に作る流れ。ホストの側に置ける。
- **考えの言い換えと系譜** — 文を書き換え、元の文とのつながりをたどる操作。
- **変化の予算と承認待ち** — 一定期間の変化量を制限し、提案を承認まで保留する仕組み。
- **版の写しと復元** — 過去の版を指定して、状態を読んだり戻したりする操作。
- **共通の会話の記憶** — 相手をまたいで、会話の原文を共有する Scope。
- **場ごとの記憶** — 同じ相手との会話を、作業や場で分けて思い出す仕組み。
- **外の記憶の取り込み** — ホストが別に管理する記憶を、人格の経験や背景として読み込む仕組み。
