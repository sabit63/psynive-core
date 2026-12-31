# 運用の仕様

この文書は、人格を用意し、育て、直し、点検する、運用の機能を記す。

- 2 節は、いまのコマンド（`psynive-ops` の `create`、`delete`、`reset`、`background`、`note`、`conversation`、`models`、`ls`、`learn`、`admin`、`reflection`、`inspect`、`finish-forgetting`。`crates/psynive-ops`）の動きである。一覧は Core の `Home` を使い、ほかは `Persona` を使う（[Core の仕様](../core/spec.md)の 4）。
- 3 節は、SDK にあって運用の道具にないもの、使う場面で決めること、仕様を決めてまだ実装していないものである。
- SDK の動きは[Core の仕様](../core/spec.md)に、運用と初期構築の理由は[運用の設計判断](decisions.md)に、SDK 本体の理由は[Core の設計判断](../core/decisions.md)にある。

## 目次

1. [線](#1-線)
2. [いまあるもの](#2-いまあるもの) — [2.1 人格を作る](#21-人格を作る) / [2.2 学び](#22-学び) / [2.3 人の手で取り消す操作](#23-人の手で取り消す操作) / [2.4 内省の運用](#24-内省の運用) / [2.5 点検](#25-点検) / [2.6 忘却の後片付け](#26-忘却の後片付け) / [2.7 背景の管理](#27-背景の管理) / [2.8 人格の削除とリセット](#28-人格の削除とリセット) / [2.9 覚え書きと過去の会話](#29-覚え書きと過去の会話) / [2.10 モデルの設定](#210-モデルの設定)
3. [まだないもの](#3-まだないもの)

## 1. 線

- 運用者は、信頼された人と、その人が回す道具である。人格を作るときに作者と話す AI も、運用者の側にいる（2.1.1）。運用の機能は、相手と話す AI に渡さない。
- 運用は、相手をまたぐ材料を扱う。そこで得た材料を、応答に使わない（[Core の仕様](../core/spec.md)の 4）。
- 内省、まとめる手順、Vector、背景の知識のモデルは、運用の側で呼ぶ。
- 同じ `memory.db` を排他で開けるのは 1 プロセスだけである。ほかのプロセスが使用中で排他を取れないときは、時間をおいて再実行する。

## 2. いまあるもの

**ヘルプと版。** `psynive-ops --help`（`-h`）と `psynive-ops help` はコマンドを準備、データとモデル、学習、点検と保守の 4 組に分けて示す。`psynive-ops help models set` と `psynive-ops models set --help` は同じ操作の引数を示す。`psynive-ops --version`（`-V`）は道具の版を示す。`admin apply --version <N>` の N は従来どおり人格の状態の版である。

**出力と終了コード。** 結果と待機の案内は標準出力、警告とエラーは標準エラー出力に出す。正常終了は 0、引数の誤り、`--confirm` の ID 不一致、非対話での実行時の確認省略、SDK の操作の失敗などは 1 である。端末で確認中の取消しは変更せず 0 で終わる。`learn` では各回の結果とコマンドの成否を分ける（2.2）。

**JSON 出力。** 下記の書式で `[--json]` と記した操作では、`--json` を付けると成功時に標準出力へ JSON の値を 1 つ書く。空の一覧は `[]` である。変更を伴う操作では `action`、`persona`、`dry_run` を含むオブジェクトを返す。時刻は Unix 時刻のミリ秒で表す。エラーは標準エラー出力に出す。

**端末での確認。** `delete`、`reset`、`background delete` で `--dry-run` と `--confirm` をどちらも指定しなかった場合、標準入力・標準出力・標準エラー出力がすべて端末で、`TERM` が `dumb` ではなく、`--json` もないときだけ対話で確認する。下見（`Delete plan` または `Reset plan`）、質問、完了や取消しの案内は標準エラー出力に出す。最初の選択は `Cancel` である。操作を選んだ後、人格の ID（`background delete` では原文の ID）を入力し、完全に一致した場合だけ実行する。空入力、ID の不一致、Esc、Ctrl-C で確認を取りやめると `Cancelled. Nothing was changed.` と表示して 0 で終了する。対話できない場合は `--confirm` が必要である。`--force` でも確認は省けない。

**家と人格の ID。** どのコマンドも、家を `--home`、環境変数 `PSYNIVE_HOME`、利用者のホームの `.psynive` の順で決める。相対パスは起動時の作業フォルダを基に絶対パスにする。選んだ値が空か、家が求められなければ失敗する。人格は `--persona` で指す。既定の人格はない。`admin preview` の適用の行と、`learn` の再開の案内には、家の絶対パスと人格の ID が入る。

**引数の書き方。** `--名前=値` の形を使えるのは `--partner`、`--text`、`--query` だけである。空の値は受け付けない。相手の ID、覚え書き、問いが `--` で始まるときは、`--partner=<id>`、`--text=<text>`、`--query=<text>` の形で渡す。たとえば、`--partner=--alice`、`--query=--help` と書く。UTF-8 として読めないコマンドライン引数があれば、パニックを起こさず、標準エラー出力に理由を示して失敗する。

環境変数 `PSYNIVE_HOME` などから決めた家のパスが UTF-8 で表せない場合、`admin preview` は文字を置き換えた `admin apply` の行を出さずに失敗する。`learn reflection` は、未処理の痕跡の数や入力が大きすぎた相手と必要なバイト数、入力拒否の相手と会話を示し、`reflection status` と `reflection clear` の実行例を省く。

```
psynive-ops ls [--home <家>] [--json]
```

- `<home>/personas/<id>/` のフォルダ名が人格の ID である。形は `[a-z0-9][a-z0-9_-]{0,39}` である。Seed の名前が同じでも、別の ID で作れる。
- `ls` は ID の昇順に、ID と Seed の名前を 1 行ずつ示す。開けない候補には理由を示す。仮のフォルダは出さない。家や `personas/` がなければ、何も作らずに空と知らせる。`--json` では各要素に `id` と `name` が入り、開けないときは `name` が `null` になり、理由が `error` に入る。
- 既存の人格を移すときは、使うプロセスを全部止め、フォルダごと `<home>/personas/<id>/` に移す。持ち込むフォルダの名前にも ID の規則が当てはまる。
- 使用中は人格のフォルダを動かさず、名前を変えず、差し替えない。同じ Seed から作った別の人格は、Seed の比較では見分けられない。
- シンボリックリンクは使える。同じ実体に 2 つの ID を付けない。片方の忘却がもう片方にも及ぶ。

### 2.1 人格を作る

```
psynive-ops create --seed <seed.json> --persona <人格の ID> [--home <家>] [--backgrounds <backgrounds.json>] [--models <models.json>]
psynive-ops create --persona <新しい人格の ID> --from <元の人格の ID> [--home <家>] [--models <models.json>]
```

人格を作るのは、このコマンドだけである。`learn`、`admin`、`reflection`、`inspect`、`finish-forgetting` は、作った人格のフォルダだけを開き、なければ何も作らずに失敗する。`persona.db` の Seed か `memory.db` が欠けたフォルダも、DB を作り直さずに失敗する。

`--seed` と `--from` は、どちらか一方を必ず指定する。`--from` は同じ家にある人格の Seed と共通の背景を使う（2.1.5）。`--backgrounds` は `--seed` とだけ併用できる。`--from` で作った人格に背景を足すときは、作ったあとで `background add` を使う（2.7）。

#### 2.1.1 ファイルから作る手順

作者が、作る側の AI と話しながら決める。既存のキャラクターから作るときも、新しく作るときも、同じ手順である。理由は[運用の設計判断](decisions.md)の 2 にある。

| 作者の意図 | 置き場 |
| --- | --- |
| いつも持つ芯 | Seed の `profile`、`voice`、`beliefs` |
| 経験で覆ってよい考え | Seed の `revisable_beliefs`（変わりうる初期の考え） |
| 要るときに読む資料 | 背景の記憶 |
| その相手について、毎回考えに入れる前提 | 覚え書き |
| 経験として、学び直させたい会話 | 会話として保存し、内省させる |

| だれ | すること |
| --- | --- |
| 作者 | 資料を渡す。置き場、文、共通にするか相手ごとにするか、相手の ID を決める。確かめた結果を見て、使い始めるかを決める |
| 作る側の AI | 資料を読んで案を示す。入力を書き、作って確かめ、結果を作者に見せる |

作る側の AI は、運用者の側で、このコマンドと 2.1.4 の確かめを回す。相手と話す AI と同じホストでもよいが、作るのは作者が呼んだときだけで、相手と話す会話とは別の会話でする。作る会話には、ほかの相手の資料が入るためである。

1. 作者が資料を渡す。作る側の AI は、資料を読み、置き場ごとの案を示す。作者が決める。
2. 作る側の AI が、決まった内容で `seed.json` と、要れば `backgrounds.json` と `models.json` を書き、作者に見せる（2.1.2）。作ったあとにモデルを設定する場合は、作者が 2.1.4 の結果を見て使い始めると決め、設定を認めてから、`models set`（2.10）で `models.json` を適用する。
3. 作る側の AI が、新しい ID で作る（2.1.3）。
4. 作る側の AI が、取り込んだ中身と、応答に渡る材料を確かめ、作者に見せる（2.1.4）。
5. 直すところがあれば、1 か 2 に戻り、別の新しい ID で作り直す。例えば、`aoi-trial-1` で確かめてから `aoi` を作る。不要になった試行用の人格は `delete` で消せ、経験だけを消して初期状態に戻すときは `reset` が使える（2.8）。

確かめで発言を保存していなければ、確かめた人格をそのまま使い始めてよい。覚え書きと、経験として学び直させる過去の会話は、作ったあとで取り込める（2.9）。

#### 2.1.2 入力を書く

```json
{
  "name": "アオイ",
  "profile": "あなたはアオイ。相手の話し相手になる。",
  "voice": { "first_person": "私", "style": ["です・ますの丁寧な言葉で話す。"] },
  "beliefs": ["分からないことは、分からないと言う。"],
  "revisable_beliefs": ["相談を受けたときは、まず事情を詳しく聞くのがよい。"]
}
```

- `name`、`profile`、`beliefs` は必ず書く。固定の考えがなければ、`beliefs` は空の配列にする。`revisable_beliefs`、`traits`、`values`、`voice`、`value_shift_steps` は省ける。値の範囲と既定は、[Core の仕様](../core/spec.md)の 3 にある。
- 型にない欄があれば、作らない。書き誤った欄が、省いた欄として読まれないためである。`traits` と `values` の各要素と、内容のある `voice` は、JSON のオブジェクトで書く。`voice` には、`first_person`（文字列）と `style`（文字列の配列）だけを書ける。
- `profile` と `voice` は、毎回全文が渡る。長い来歴や台詞集は、背景に置く。
- 固定の考えは、文字予算を超えても渡る。変わりうる考えは、反証や文字予算で渡らなくなることがある。どちらも、文は書き換わらない（[Core の仕様](../core/spec.md)の 5.4）。同じ文を両方に書いても、SDK は拒まない。
- 背景の JSON は、配列である。要素ごとに、`text`、任意の `partner_id`（省くと共通の背景）、任意の `occurred_at`（RFC 3339）を持つ。`text` は 1〜1,048,576 字（Unicode スカラ値）で、NUL を含めない。任意の 2 欄は、書くなら文字列で、`null` は使えない。ほかの欄があれば、作らない。
- 背景は、一度に読ませたいまとまりを 1 要素にする。SDK は、分けも要約もせず、当たった原文を全文渡す。共通と相手ごとを合わせて 5 件までで、両方が届く保証はない。毎回要る前提は、背景に置かない（[Core の仕様](../core/spec.md)の 5.8）。
- 共通の背景は、どの相手にも渡りうる。だれに渡ってもよい文だけを、共通にする。作る側の AI は、共通にする文を作者に示す。元の資料や発言を忘却しても、Seed と背景に写した文は残る。
- 内省とまとめる手順を使うなら、`models.json` を書く（[Core の仕様](../core/spec.md)の 5.8.1）。モデルを使わなくても、人格は作れる。

#### 2.1.3 新しい ID で作る

- 仮のフォルダに、Seed と背景を取り込み、`--models` のファイルを置き、全部成功してから公開する（`Persona::create`）。指定した ID のフォルダがあれば、空でも作らない。そのときは、ID と家を示し、新しい ID で作るよう案内して失敗する。失敗や取消しでは、その ID で公開しない。
- 取り込んだ Seed は、あとから短くできない。そこで、作る前に、経験がない状態での内省とまとめる手順の入力のバイト数を数える（`seed_fit`）。
- Seed、背景、モデル設定のファイルを読めないときや、書式や値に誤りがあるときは、ファイルのパスを示す。背景の要素に誤りがあれば、入力順に 0 から数えた位置も `background[0]` の形で示す。
- `models.json`、Seed、背景の JSON は、どの階層でも同じオブジェクト内に重複するキーがあれば、ファイル全体を拒み、人格を作らない。
- `--models` を渡すと、`models.json`（[Core の仕様](../core/spec.md)の 5.8.1 の形）を読み、有効な `reflection` と `consolidation` の節の `input_limit_bytes` と照らす。どちらかを超えれば、作らない。節がないか、`null` か、`enabled` が `false` なら、照らさない。読み方は `learn` と同じで、Core の `ModelsJson` が持つ。JSON のオブジェクトでないか、照らす 2 つの節のうち有効な節が読めなければ（型にない欄があるときを含む）、作らない。`create` では生成器を組み立てないので、キーの取得や接続先・タイムアウトの検査は `learn` のときになる。有効な `vector` の節と、そこに書いた `materials` は、JSON のオブジェクトであることを確かめる。`vector` と `knowledge` の設定を型に読むのは、`learn` が使うときである。
- `--models` で渡したファイルは、そのまま人格のフォルダの `models.json` になる。Seed と背景と一緒に公開するので、設定だけが欠けた人格はできない。
- 作れたら、まず取り込んだ数を 1 行で出す。固定の考え、変わりうる考え、気質、価値観、共通の背景、相手ごとの背景の数である。同じ範囲、同じ文、同じ時刻の背景が入力に複数あれば、1 件と数える。時刻はミリ秒に直して比べ、省略したもの同士も同じ時刻として扱う。
- 続けて、2 つの入力のバイト数を出す。照らした節には、上限を添える。上限と同じでも作れる。経験が増えると、入力は大きくなる。

#### 2.1.4 使い始める前に確かめる

```
psynive-ops admin ls --persona <人格の ID> [--home <家>] --partner <id>
psynive-ops inspect context --persona <人格の ID> [--home <家>] --partner <id> --query <問い>
```

| 確かめること | 経験を入れる前に期待すること | 読むもの |
| --- | --- | --- |
| 考え | 書いた文がすべてあり、固定の Seed と変わりうる Seed に分かれ、どれも確立している | `admin ls` |
| 価値観 | 現在と Seed の段階が同じで、上下の単位が 0 である | `admin ls` |
| プロフィール、話し方、気質 | 書いたとおりの文と段階である | `inspect context` |
| 背景の範囲 | 相手ごとの背景は、その相手にだけ届く。ほかの相手の背景は、どの問いでも届かない | `inspect context` を、相手を変えて |
| 背景の当たり方 | 相手が言いそうな問いで、読ませたい資料が届く | `inspect context` を、問いを変えて |

- `inspect context` は、相手も会話も登録しない（2.5）。初めて会う相手の ID でも試せる。
- `inspect context` は、語の一致だけで背景を引く。`vector` を有効にしても、`inspect context` では意味の検索で何が当たるかは確かめられない。
- 資料にある語をそのまま問いにしても、当たらないことがある（[Core の仕様](../core/spec.md)の 7 の「背景の検索」）。いくつかの言い方で試し、当たらなければ、資料の分け方と書き方を直して作り直す。
- 問いに一致した共通の背景とその相手に限る背景は、`inspect context` の `Background` 欄に合わせて 5 件まで表示する（[Core の仕様](../core/spec.md)の 5.8）。

#### 2.1.5 既存の人格から始める

`create --from` は、同じキャラクターを別の会話のために、経験のない状態から始める。元の人格を開き、1 回の `Persona::operate` で `Psynive::seed_template` を呼ぶ。取り出した Seed と共通の背景を、新しい ID で `Persona::create` に渡す。

| 元の人格にあるもの | 新しい人格 |
| --- | --- |
| Seed（変わりうる初期の考えの文を含む） | 写す |
| 共通の背景 | 実行した時点で残っているものを、文と時刻のまま写す。時刻のない背景は、時刻のないまま写す |
| 相手ごとの背景 | 写さない |
| 学びの方針の上書き・無効化と改訂履歴 | 引き継がない。Seed の `learning_direction` から始める |
| 会話、覚え書き、痕跡、学んだ考え、証拠、価値観の変化、履歴、モデル呼出し記録 | 写さない |
| Vector、知識グラフ | 写さない。モデルを設定すれば、写した背景から作り直せる |
| `models.json` | 写さない。要るなら `--models` で渡す |

- 共通の背景は、背景の時刻、なければ保存した時刻で古い順に並べる。同じ時刻なら保存順を保つ。この並びは取り込み順である。時刻のない背景は、写し先では写した時刻を使って並べるため、時刻のある背景との前後が変わることがある。抽出時は重複を残す。同じ文と時刻の背景は、新しい人格への取り込み時に 1 件になる。
- Seed の `voice`、入力のバイト数、`--models` の検査はファイルから作るときと同じである（2.1.2、2.1.3）。
- 元の人格がない、Seed や `memory.db` が欠けている、使用中であるなどの理由で開けないときや、Seed や共通の背景を読めないときは、新しい人格を作らずに失敗する。使用中なら時間をおいて再実行するよう案内する。元の人格全体の整合性は調べない。
- 元の人格の Seed、背景、経験、設定は変えない。開くときに、SDK が DB の復旧やスキーマの補完を書き込むことはある。
- 成功時は 2.1.3 の件数と入力のバイト数に加え、元の人格の相手ごとの背景、モデル設定、学びの方針の上書きを写していないことを示す。相手ごとの背景の取り込みは 0 件で、元に何件あるかは調べない。
- 作ったあとの確かめ（2.1.4）は、ファイルから作ったときと同じである。新しい人格では、元と同じ相手の ID を使える。

**限界。** 写すのは、作者が共通として登録した資料である。作者が会話をもとに書いた文が Seed や共通の背景にあれば、それも写る。由来の記録がないため、見分けられない（[運用の設計判断](decisions.md)の 2）。

### 2.2 学び

オプションの一覧は `psynive-ops help learn` で確認する。`learn` の処理名は位置引数で、処理ごとに指定できる組合せは次の 3 通りである。

```
psynive-ops learn <reflection|consolidation> --persona <人格の ID> [--home <家>] [--max-steps <N>] [--wait-in-use <秒>] [--retry-api <N>] [--max-calls-24h <N>]
psynive-ops learn <vector|knowledge> --persona <人格の ID> --partner <id> [--home <家>] [--max-steps <N>] [--wait-in-use <秒>]
psynive-ops learn run --persona <人格の ID> [--home <家>] [--partner <id>] [--max-steps <N>] [--deadline-secs <秒>] [--wait-in-use <秒>] [--retry-api <N>] [--max-calls-24h <N>]
```

| 処理 | すること |
| --- | --- |
| `reflection` | 内省。未処理の発言のある会話を 1 つ選び、モデルに提案させ、検査して適用する（[Core の仕様](../core/spec.md)の 5.9） |
| `consolidation` | まとめる手順。相手ごとの考えを、人格自身の経験則にまとめる（[Core の仕様](../core/spec.md)の 5.4） |
| `vector` | 許した会話、背景と背景由来の知識を、1 回分だけ埋め込む（[Core の仕様](../core/spec.md)の 5.8.1） |
| `knowledge` | 背景から知識グラフを作る（[Core の仕様](../core/spec.md)の 5.8.2）。`vector` の設定から背景の埋め込みを組む。組めなければ、Entity が同じかの判断を省き、組み立てに失敗したときは警告する |

**一巡する。** `learn run` は、指定した人格の `models.json` で有効な処理を一巡して終了する。ファイルがなければ全処理を、節がないか `null` または `enabled: false` ならその処理を飛ばす。測定用の [`psynive_ops::Hooks`](../../crates/psynive-ops/src/learn.rs) とは併用できない。

1. `reflection` で内省する。
2. `consolidation` で相手ごとの考えをまとめる。
3. 対象の相手全員について、順に `knowledge` を進める。
4. 同じ順で全員の `vector` を進める。これにより、今回取り出した知識も同じ一巡で埋め込める。

`--partner <id>`（例は `--partner=--alice`）を渡すと、3 と 4 だけをその相手に絞る。指定した ID は内省の前に検査し、形式が誤っていればモデルを呼ばずに終了する。省くと、3 と 4 の少なくとも一方が有効な場合に限り、相手を一度調べる。`persona.db` の登録と `memory.db` の `partner-X`、`notes-X`、`background-X` から相手の ID を集め、重複を除いて昇順に並べる。共通の背景だけでは相手は決まらない。相手がいなければその旨を表示し、3 と 4 を飛ばす。

- `--max-steps` は処理ごとの上限で、3 と 4 ではさらに相手ごとに数え直す。既定は 1 である。
- `--deadline-secs` は `run` 専用で、起動からの制限時間を正の 64 ビット符号なし整数の秒数で指定する。省略時は時間を制限しない。各処理、各回、待機の前に残り時間を確かめ、フォルダの空き待ちも API のやり直し待ちも残り時間に収める。期限に達したら `Learning deadline reached.` と出して終了する。実行中の 1 回は結果の確定まで待つため、終了時刻は期限を過ぎることがある。
- 処理の順と相手の ID 順は毎回同じである。前の処理や相手に時間を使い切ると、後ろの処理や相手には何度起動しても順番が回ってこない。`--deadline-secs` を指定するときは、`--max-steps` と `--retry-api` を小さめにし、最後の相手まで進めているかを出力で確かめる。
- `--wait-in-use` は相手の一覧取得を含む一巡全体で分け合う。`--retry-api` と `--max-calls-24h` は 1 と 2 だけに効く。下表のとおり両処理の呼出しを合算し、上限に達しても 3 と 4 には進む。
- 失敗したら処理名と理由、相手別ならその ID を標準エラー出力に示し、独立した処理を続ける。空き待ちを使い切った場合や、1 と 2 で最後の回が API 障害だった場合も失敗に含める。API 障害のあと、やり直せずに期限に達した場合も失敗のままである。
- 3 と 4 では、設定やキーを読み込めないとき、人格のフォルダを開けないとき、処理結果に API 障害が報告されたときは、その処理の残りの相手を飛ばす。同じ設定や共通の背景で同じ失敗を繰り返さないためである。`knowledge` で残りの相手を飛ばしても、`vector` は最初の相手から実行する。相手固有の保存エラーなら次の相手に進む。相手の一覧取得に失敗したら、3 と 4 は実行できない。
- 最後に失敗箇所をまとめて終了コード 1 を返す。失敗がなければ期限到達や呼出し上限だけでは失敗にせず、0 を返す。取消しはその時点で一巡を打ち切り、取消しのエラーを返す。

```sh
psynive-ops learn run --persona aoi --max-steps 4 --deadline-secs 600 --wait-in-use 60 --retry-api 2 --max-calls-24h 200
```

**処理を個別に実行する。** 以下は処理を 1 つ選んだ場合の動きである。各回の出力と実行管理の規則は、上記の違いを除いて `run` でも共通である。

- `--max-steps`、`--retry-api`、`--max-calls-24h` は正の 32 ビット符号なし整数、`--wait-in-use` は正の 64 ビット符号なし整数である。重複指定はできない。
- `--partner` は、`vector` と `knowledge` では要り、ほかでは渡せない。
- Unix では、`learn` の実行中に 1 回目の Ctrl-C（`SIGINT`）で Core に取消しを伝え、失敗で終わる。フォルダの空きや API のやり直しを待っていれば待ちを打ち切る。結果の確定に入っていれば、確定を待って結果を出してから終わる。2 回目の Ctrl-C では、確定中でも直ちに終了する。起動時から `SIGINT` を無視する設定は引き継ぐ。
- `--max-steps` は、1 回の起動で進める回数で、正の整数である。既定は 1 で、仕事がなくなれば早く終わる。1 回ごとに、結果を 1 行で出す。内省で入力が大きすぎた回や入力拒否の回に再開の案内を添えると、2 行になる（下）。`Failed`・`Invalid`・`Rejected`・`NotPermitted` でも結果を出して次の回へ進む（`--retry-api` を付けたときの `Failed` は下のとおり）。待ちとやり直しは、下の実行管理のオプションを付けたときだけ行う。
- 仕事がなければ `{処理} idle` と出す。仕事があれば、`vector` は `VectorReport` のデバッグ表示、`knowledge` は `outcome` のデバッグ表示と `calls`、`invalid` の数を出す。これらの報告内の API 障害は、コマンドを失敗にしない。
- 内省で仕事がなくなったとき、未処理の痕跡が残っていれば、その数を示す。家のパスを UTF-8 で表せれば、飛ばした相手を見る `reflection status` の行も出す（2.4）。
- 内省で入力が大きすぎた相手があれば、その相手と必要なバイト数を示す。家のパスを UTF-8 で表せれば、上げる欄（`reflection.input_limit_bytes`）と、入力を減らしたときに外す `reflection clear` の行を出す（2.4）。ほかの相手の内省は続ける。
- 内省で HTTP 400・413・422 を受けたら、同じ設定で入力だけを `psynive` に替えて 1 回確認する。`--max-calls-24h` で確認分が残らない場合は下記のとおり省く。確認したときは `--retry-api` の有無を問わず、確認を含めて `--max-steps` の 1 回、モデル呼出しは 2 回となる。確認が成功し、リース、版、材料が有効なら `reflection input rejected` と元の HTTP 状態、相手、会話、呼出し数を示す。家を UTF-8 で表せれば `reflection clear` の行も出す。やり直しを消費せず、残りの回でほかの相手へ進む。この結果で終われば成功（終了コード 0）である。
- 確認が成功しても、確定時に材料が変わっていれば `reflection rejected (input changed during probe)`、版が変わっていれば `reflection rejected (version changed during probe)`、リースを失っていれば `reflection rejected (lease lost during probe)` と表示する。いずれも同じ行に `partner_id`、`session_id`、`calls=2` を添える。入力拒否の印は付けず、`--retry-api` の有無を問わず次の回へ進む。この結果で終われば成功（終了コード 0）である。
- 確認も失敗した場合、印を付けず元の HTTP 障害を `Failed` として示す。確認の障害も併記する。`--retry-api` があれば、確認だけが一時障害でも元の状態に従って失敗で終わる（終了コード 1）。確認中の取消しは `Cancelled` とする。実行管理の指定がなければ通常の `Failed` と同様に次の回へ進み、最後が `Failed` でも成功で終わる。設定ミスが続くと同じ会話に毎回 2 回の呼出しがかかりうる。
- まとめる手順の入力が上限を超えると、必要なバイト数と `consolidation.input_limit_bytes` の値を示して失敗する。モデルは呼ばない。入力を縮めないので、上限を上げるまで同じ失敗になる（[Core の仕様](../core/spec.md)の 5.4）。それより前に進めた回の結果は残る。
- フォルダの `models.json` で、処理ごとのモデルと、有効か無効かを選ぶ。ファイルは、`create --models` で作るときに置くか、作ったあとで `models` を使って編集する（2.10）。ファイルがなければ全節が未設定になる。Core が選んだ処理の節だけを読み、キーは環境変数から引く（[Core の仕様](../core/spec.md)の 5.8.1）。選んだ処理の節がないか無効なら、`{処理} is not configured or is disabled.` と出して成功で終わる。
- 内省とまとめる手順では、モデルを呼ぶ前の許可と、呼んだ回の使用量の記録が、[Core の仕様](../core/spec.md)の 5.9 による。

**実行管理。** 定時に回すハーネスのためのオプションである。付けなければ、動きは変わらない。いつ回すかは、決めない（3.1）。理由は[運用の設計判断](decisions.md)の 4 にある。

| オプション | 処理 | すること |
| --- | --- | --- |
| `--wait-in-use <秒>` | 4 つ全部 | ほかのプロセスがフォルダを使っている（`in_use`）あいだ、合計でこの秒数まで待ってやり直す。間隔は 1 秒から倍にし、30 秒までにする。待ち切れば、いまと同じく失敗する |
| `--retry-api <N>` | `reflection`、`consolidation` | 一時的な API 障害（接続、時間切れ、HTTP 408・429・5xx）なら、待って同じ回を、続けて N 回までやり直す。待ち時間は 30 秒から倍にし、5 分までにする。応答を受け取れた回で、数え直す。ほかの API 障害（認証、そのほかの HTTP の状態、応答の誤り、入力上限の食い違い、取消し）は、待っても直らないので、やり直さずに止まる。まとめる手順での出力の打ち切りや本文が空の応答も `Failed(InvalidResponse)` となり、やり直さずに止まる |
| `--max-calls-24h <N>` | `reflection`、`consolidation` | 各回とやり直しの前に、モデルを呼んだ記録（`inspect calls` と同じもの）を読み直し、内省とまとめる手順を合わせた直近 24 時間の回数が N 以上なら、進めずに終わる |

- やり直しは、`--max-steps` に数えない。
- `--max-calls-24h` は確認分も数える。残り 1 回なら初回は呼ぶが、拒否されても確認せず、印を付けない。初回の障害と `24-hour call limit leaves no call for the probe (limit N).` を示して失敗で終わる。N は指定した上限で、確認を省いた時点の実測回数は表示しない。`--max-calls-24h 1` では確認が一度もできず、同じ会話が先頭に残りうる。
- 待つときは、秒数と理由を 1 行で出す。各回の開始前や再試行前に呼出し回数を集計して上限に達していれば、実測回数と上限を 1 行で出して終わる。直前の回が `Failed` なら失敗、それ以外は成功で終わる。
- `--retry-api` でやり直しを使い切ったときと、待っても直らない API 障害のときは、理由、処理、相手、会話を示して失敗で終わる（`consolidation` は相手と会話を持たないため `n/a` となる）。先頭の会話が同じ障害で止まり続けるときに、場所を知るためである。
- `reflection` と `consolidation` でどれかのオプションを付けていて、最後の回が `Failed` なら、失敗で終わる。直後に仕事がなくなったときも、`idle` と必要な案内を出してから、直前の API 障害を `idle after API failure` として報告し、失敗で終わる。定時に回すハーネスが、障害に気づけるようにするためである。`vector` と `knowledge` の API 障害は対象外である（3.1）。
- 回数の上限は、読んでから呼ぶまでのあいだにほかのプロセスが呼べば、超えうる。記録の漏れ（[Core の仕様](../core/spec.md)の 7）も、数えられない。
- `reflection` と `consolidation` は、モデルを呼ぶあいだ DB のロックを解放し、人格単位のリース（[Core の仕様](../core/spec.md)の 5.9）で実行権を守る。この間はほかのプロセスも人格を開ける。材料の準備中と結果の確定中は `in_use` になりうる。別のプロセスが有効なリースを保持していれば、`{処理} leased by {種別} until {期限}` を 1 行出して終了する（通常は成功で終わる。実行管理オプションを付けていて直前の回が `Failed` だった場合は失敗で終わる）。測定で使うライブラリの `Hooks` 経由では `models.json` を使わず、内省かまとめの生成器と観測用の関数を渡す。実行管理の 3 オプションとは併用できず、生成中も DB を保持する。有効なリースがあればエラーになる。
- `knowledge` は背景の仕事を 1 件予約し、両 DB を閉じて生成と入力拒否の確認を行う。開き直して使用量と結果を記録する。確定時の競合ではモデルを呼び直さない（[Core の仕様](../core/spec.md)の 5.8.2）。
- `vector` は対象を選んで人格単位の `vector_lease` を取り、両 DB を閉じて埋め込む。複数の `learn run` が重なっても、リースが有効な間は後続の処理が `vector leased by vector until {期限}` を表示し、同じ埋め込みを呼ばない。内省・まとめと対話は続けられる。完了・失敗・取消しのいずれでもリースの解放を試み、`in_use` なら最大 5 秒間再試行する。解放に失敗しても元の結果を返し、リースは期限切れ後に回収されるまで残り得る。API 障害や送信の不許可では `memory.db` を開き直さない。確定時の `in_use` では埋め込みを呼び直さず、同じ結果の確定を最大 660 秒間再試行する（[Core の仕様](../core/spec.md)の 5.8.1）。
- リース喪失による却下（`LeaseLost`）は `{処理} rejected (lease lost)` と出す。確定時の `in_use` は Core 内で再試行し（モデルを二重には呼ばない）、待ち切れば失敗で終わる。

```sh
psynive-ops learn reflection --persona aoi
psynive-ops learn consolidation --persona aoi
psynive-ops learn vector --persona aoi --partner alice --max-steps 8
psynive-ops learn knowledge --persona aoi --partner alice
psynive-ops learn reflection --persona aoi --max-steps 20 --wait-in-use 60 --retry-api 3 --max-calls-24h 200
```

### 2.3 人の手で取り消す操作

```
psynive-ops admin ls --persona <人格の ID> [--home <家>] --partner <id>
psynive-ops admin preview --persona <人格の ID> [--home <家>] <操作>
```

適用時は下見で得た版を指定する。

```
psynive-ops admin apply --persona <人格の ID> [--home <家>] --version <N@UUID> <操作>
```

<操作> は、`delete-belief <belief_id>`、`remove-support <belief_id> <trace_id>`、`remove-counter <belief_id> <trace_id>`、`remove-replacement <belief_id>`、`remove-exception <belief_id>`、`remove-value-evidence <value_id> <trace_id>`、`reset-value <value_id>` のどれかである。

- `belief_id` と `trace_id` は正の 64 ビット符号付き整数である。
- `admin apply` の `--version` には、下見時の人格の `state_version`（0 以上の 64 ビット符号なし整数）と `generation_id` を `@` で結んだ値を指定する。数値だけの古い下見は取り直す。リセット・同じ ID の再作成後は版が同じでも失敗する。有効な内省・まとめのリースがある間も適用できない。
- `ls` は、価値観と、共通の考えと、指定した相手の考えを読む。考えには、固定の Seed か、変わりうる初期の考えか、それ以外かを示す。考えごとに、指定した相手の痕跡を発言順に並べ、痕跡の ID、支持か反証か、生成元かどうか、会話の ID、本文の抜粋を示す。ほかの相手の結びつきは件数だけを示す。まとめには、元の考えの ID も示す。例外の経験則には、元の経験則の ID を示す。
- 価値観にも、指定した相手の痕跡を発言順に並べ、痕跡の ID、支持か反証か、会話の ID、本文の抜粋を示す。ほかの相手の結びつきは件数だけを示す。
- `admin ls` と `inspect traces` の抜粋は先頭 80 字までで、続きがあれば `…` を付ける。
- `admin ls` は、考えと価値観の文、発言の抜粋に含まれる改行や端末の制御文字、行区切り・段落区切り（U+2028・U+2029）をエスケープし、各項目を 1 行に収める。
- `preview` で影響と版を確かめ、取り消すときは表示された `apply` の行をそのまま使う。`apply` は適用後の版と影響を示す。`preview` と `apply` は操作が却下されれば失敗する。版の不一致なら指定した版と現在の版を示すので、もう一度下見する。
- `persona.db` のないフォルダは、開かずにエラーにする。打ち間違えた ID で、新しい人格を作らないためである。
- 示す中身、版の照合、取り消しの規則は、[Core の仕様](../core/spec.md)の 5.11 にある。

```sh
psynive-ops admin ls --persona aoi --partner alice
psynive-ops admin preview --persona aoi delete-belief 12
psynive-ops admin preview --persona aoi remove-support 18 42
psynive-ops admin preview --persona aoi remove-counter 18 43
psynive-ops admin preview --persona aoi remove-replacement 18
psynive-ops admin preview --persona aoi remove-exception 15
psynive-ops admin preview --persona aoi remove-value-evidence respect_autonomy 42
psynive-ops admin preview --persona aoi reset-value respect_autonomy
```

以下は実際に状態を変更する例である。対象の ID と版は、その操作の直前に `preview` で確認する。

```sh
psynive-ops admin apply --persona aoi --version 35@e845578f-0157-422f-8e1d-1bbb14306d82 delete-belief 12
```

支持を 1 件だけ取り消す場合も、その操作の下見で表示された版を使う。

```sh
psynive-ops admin apply --persona aoi --version 36@e845578f-0157-422f-8e1d-1bbb14306d82 remove-support 18 42
```

#### 学びの方針

```sh
psynive-ops admin direction show --persona aoi
psynive-ops admin direction set --persona aoi "選択の理由を確かめる" --version 35
psynive-ops admin direction set --persona aoi --file direction.txt
psynive-ops admin direction clear --persona aoi
psynive-ops admin direction reset --persona aoi
```

- `show` は人格の `state_version` と、実効の方針の文、出所、改訂番号 `revision`、更新時刻を JSON で返す。`inspect state` でも確認できる。
- `set` は引数の文または `--file` で指定した UTF-8 ファイルを使う。ファイルの末尾の改行（LF または CRLF）を 1 つだけ除き、ほかの改行や空白は保つ。NUL、空白だけの文、2,000 Unicode スカラ値を超える文は拒む。
- `clear` は Seed の指定も含めて方針を無効にし、`reset` は Seed の指定に戻す。どちらもこれまでの経験は残す。
- 変更時の任意の `--version <N>` は `show` が返す数値の `state_version` を照合する。`revision` は方針だけの改訂番号である。省略すると実行時の版を使う。人格を作り直したら `show` で再確認する。内省・まとめのリースが有効なら更新できない。選択と文が同じなら両方の番号を保ち、変わればどちらも 1 進める。
- 変更は以後の応答と通常のまとめに反映する。`inspect history` には操作と改訂番号を記し、文は残さない。

### 2.4 内省の運用

```
psynive-ops reflection status --persona <人格の ID> [--home <家>] [--json]
psynive-ops reflection clear --persona <人格の ID> [--home <家>] --partner <id>
```

`reflection status --json` は未処理件数（`pending_traces`）、失敗回数の上限（`failure_limit`）、失敗・容量超過・入力拒否の一覧（`failures`、`too_large`、`input_rejected`）、リース（`lease`、なければ `null`）を返す。

- 内省は、失敗が 3 回に達した相手、入力が大きすぎた相手、入力拒否の印のある相手を飛ばす。入力が大きすぎた相手は、控えた必要なバイト数が `models.json` の `input_limit_bytes` を超えるあいだ飛ばす。飛ばした相手の痕跡は、未処理のまま残る（[Core の仕様](../core/spec.md)の 5.9）。
- `status` は、未処理の痕跡の数、相手ごとの失敗の回数、入力が大きすぎた相手の必要なバイト数、入力拒否の印（相手、会話、HTTP 状態、モデル、入力上限、記録時刻）、内省・まとめの有効なリース（種別、相手、会話、有効期限。なければ `none`）を示す（`reflection_status`）。
- `clear` は、指定した相手の失敗の回数、必要なバイト数の控えと入力拒否の印を外す（`clear_reflection_failures`）。消すものがなくても、その旨を出して成功する。版は進まない。次の `learn reflection` から、その相手も選択の対象になる。
- 入力拒否の印は相手の後続の会話にも効く。確認成功は一時的な不整合でも起こりうる。期限はなく、モデルや `input_limit_bytes` を直したあとは手動で `clear` する。SDK でその相手に空を含む提案を適用したときや、発言か人格の応答を新たに忘却したときも消える。覚え書きだけの忘却では消えない。
- 入力が大きすぎた相手は、`input_limit_bytes` を控えの値まで上げれば、外さなくても再開する。入力を減らしたときは、外す。
- `persona.db` のないフォルダは、開かない。

### 2.5 点検

```
psynive-ops inspect state --persona <人格の ID> [--home <家>] --partner <id>
psynive-ops inspect context --persona <人格の ID> [--home <家>] --partner <id> [--query <問い>]
psynive-ops inspect calls --persona <人格の ID> [--home <家>]
psynive-ops inspect history --persona <人格の ID> [--home <家>]
psynive-ops inspect traces --persona <人格の ID> [--home <家>] --partner <id>
```

- `state` は、共通の考えと指定した相手に限る考え（`beliefs`）、状態の版（`state_version`）、人格全体の進化の出来事の数（`event_count`、`evolution_event_count` が数える提案の適用と忘却だけ）を JSON で出す。
- 考えごとに、ID、置き換えた考えの ID、文、範囲、Seed かどうか、状態を示す。支持（`support`）と反証（`counter`）には痕跡と会話の数を、`links` には痕跡の ID と支持か反証かを示す。共通の考えでは、ほかの相手の痕跡の ID も含む。

- `context` は、その相手が新しい会話の最初の発言で問いを言ったとき、SDK が返す応答の材料を示す（`prepare_turn_context`）。文字予算、類似度の下限、埋め込みを渡さず、モデルを呼ばない。
- 節ごとに、プロフィール、話し方、気質、価値観、渡る考え、外した考えの ID、覚え書き、前の会話、問いに一致した発言、背景を出す。考えには、共通か相手に限るか、固定の Seed か変わりうる Seed かそれ以外か、係争か、文脈で効いている例外の元の ID、添えた発言を示す。外した ID は `Withheld`、`Replaced`、`Omitted` に分ける。背景には、範囲、原文の ID、時刻、全文を示す。
- 発言も応答も保存せず、相手、会話、痕跡を作らず、状態の版を進めない。会話には、保存されていない ID を使う。フォルダを開くときの DB の形の更新と環境の記録は、ほかのコマンドと同じく行う。
- 人格の名前と同じ相手の ID は拒む。
- `--query` を省くか空白だけを渡すと、背景と一致する発言を検索しない。

- `calls` は、内省とまとめる手順でモデルを呼んだ回を 1 回 1 行で示し、最後に処理とモデルごとの合計を出す（`list_model_calls`）。確認の行には `probe_of`（初回の呼出し ID）と `original_status` が付く。確認の `rejected` は返答を受け取って捨てたことを表す。`clear` 後も呼出しは残る。表示するのは適用結果の `outcome` で、`persona.db` に記録した API 障害の分類 `failure_reason` は表示しない。各回と合計の `model_id` は、`admin ls` と同じく制御文字などをエスケープして 1 行で示す。`vector` と `knowledge` の呼出しは `persona.db` には記録せず、`inspect calls` と `--max-calls-24h` の対象外である。`knowledge` の生成・確認の呼出しは `memory.db` 側に記録する。
- 使用量の分からない欄は `?` と出す。合計は分かる値を足し、一部の回に値がなければ `+?` を付ける。
- `history` は、提案の適用、忘却、まとめる手順、人の手での取り消し、方針の変更を、版の順に示す（`list_evolution_events`、`list_consolidation_events`、`list_admin_events`、`list_learning_direction_events`）。考えと痕跡は ID で示す。いまある考えの文と証拠の原文は、`admin ls` で読む。
- `traces` は、指定した相手の痕跡を、発言時刻、同時刻なら痕跡の ID の順に、1 件 1 行で示す（`list_traces`）。行には、会話の ID、内省した時刻（まだなら `no`）、いま結ばれている考えの ID と支持か反証か、発言の抜粋を出す。考えに結ばれていない痕跡も出る。
- `traces` が示すのは、考えへの結びつきだけである。価値観への結びつきは `admin ls` で読む。内省したのに考えへの結びつきがない痕跡には、内省が結ばなかったものと、あとで人の取り消しや忘却で結びつきが外れたものがある。忘れた発言の痕跡は出ない。
- `calls` と `history` は、記録を全部出す。相手や期間では絞らない。
- `persona.db` のないフォルダは、開かない。

### 2.6 忘却の後片付け

```
psynive-ops finish-forgetting --persona <人格の ID> [--home <家>]
```

- 忘却は、人格の側を確定してから原文を消す。その間で止まると、原文が記憶の側に残る。このコマンドは、すべての相手について、未処理の控えに対応する原文を消し、消した件数を出す（`finish_all_forgetting`）。残りがなければ 0 である。
- 相手は指定しない。覚え書きしかない相手にも届く。
- 残った原文は、止まった時点から、応答の材料、内省、記憶を引く入口のどれにも読まれない（[Core の仕様](../core/spec.md)の 5.10）。このコマンドは、原文を消し、人格側の忘却の控えに後片付け済みの印を付ける。
- 版は進まず、操作の記録も残さない。記憶側の削除で失敗した場合や、後片付け中に中断した場合も `finish-forgetting` を再実行できる。処理済みの原文は重ねて数えない。
- `learn vector` でも、埋め込みの前に指定した相手の忘却の後片付けをする。
- `persona.db` のないフォルダは、開かない。

### 2.7 背景の管理

```
psynive-ops background add --persona <人格の ID> [--home <家>] --backgrounds <backgrounds.json>
psynive-ops background ls --persona <人格の ID> [--home <家>] [--partner <相手の ID>] [--json]
psynive-ops background delete --persona <人格の ID> [--home <家>] --id <原文の ID> [--dry-run] [--confirm <原文の ID>] [--json]
```

- ファイルの形は、[2.1.2 の背景の JSON](#212-入力を書く)と同じである。共通の背景は、どの相手にも渡りうる（2.1.2）。
- `add` は既存の人格に背景を足し、保存が済むと終了する。知識抽出や埋め込みを進めるには、別途 `learn run`（2.2）を実行する。共通の背景だけで相手が未登録なら、`--partner` で相手を指定する。
- 相手の ID をすべて確かめてから、要素の順に保存する。同じ範囲に同じ文と時刻の背景が、この道具（`create` を含む）ですでに取り込まれていれば、もう一度は保存しない。途中で失敗した場合も、直して同じファイルを流し直せる。
- 表示する件数は、ファイル内の重複を除いて数える（2.1.3）。すでに保存してある背景も、そのファイルにあれば 1 件に数える。
- 背景の追記では版は進まない。
- `persona.db` のないフォルダは開かない。

`ls` は共通の背景と、指定した相手の背景を一覧する。`--partner` を省くと、会話のない相手を含む全相手の背景を表示する。共通の背景は一度だけ出す。各行に原文の ID（`input_id`）、範囲（`global` または `partner:<id>`）、時刻（`occurred_at`、UTC、時刻なしは `none`）、本文の先頭 80 文字を示す。続きを省いたときは末尾に `…` を付け、改行や制御文字はエスケープする。

`background delete` は `--id` で指定した背景を 1 件だけ消す。`--dry-run` は対象を表示するだけである。`--confirm` に指定した原文の ID が一致しない場合、非対話で実行時に確認を省いた場合、該当する背景がない場合は終了コード 1 を返す。端末での確認中に ID が一致しない場合や、空入力・Esc・Ctrl-C で取りやめた場合は変更せず 0 を返す。

`background ls --json` の各要素は `input_id`、`scope`（`global` または `partner`）、`partner_id`（共通なら `null`）、`occurred_at`（時刻がなければ `null`）、`excerpt` を持つ。`background delete --dry-run --json` では同じ内容を `background` に入れる。

### 2.8 人格の削除とリセット

```
psynive-ops delete --persona <人格の ID> [--home <家>] [--dry-run] [--confirm <人格の ID>] [--force] [--json]
psynive-ops reset --persona <人格の ID> [--home <家>] [--dry-run] [--confirm <人格の ID>] [--force] [--drop-backgrounds] [--json]
```

- `delete` は、`<home>/personas/<id>/` の人格データを丸ごと消す（`Persona::delete`）。消したあとは、同じ ID で `create` し直せる。`persona.db` や `memory.db` が欠けた・壊れた不完全なフォルダも消せる。
- `reset` は、会話・覚え書き・痕跡・学んだ考え・価値観の証拠・履歴・モデル呼出し記録・リース・Vector・知識グラフをすべて消し、`state_version = 0` の初期状態に戻す（`Persona::reset`）。`Seed`、`models.json`（あれば）、既定では背景（共通・相手ごと）を残す。`--drop-backgrounds` を付けると背景も消す。世代の UUID を新しくし、学びの方針の上書きや無効化は引き継がない。下見にもその旨を示す。
- **共有 DB の保護。** `persona.db` の `user_version` が共有用の `0x5053xxxx` なら、[reject_shared](../../crates/psynive-core/src/folder/manage.rs) が下見と実行の両方で `Error::UnsupportedSchema` を返す。`--force` でも削除・リセットできない。ホスト側の原文だけを残し、Scope の対応や忘却の控えを失うのを防ぐ。
- **下見と確認。**
  - `--dry-run` は、対象（人格 ID、パス、Seed 名または異常理由、シンボリックリンクか、有効なリースを読めた場合は種別と期限、`reset` で残す・消すもの）を読み取り専用で下見表示し、何も変更しない（`Persona::preview`）。
  - `--confirm <人格の ID>` は、対象の人格 ID と完全一致したときだけ非対話で実行する。一致しなければ、対象に触れずに終了コード 1 を返す。
  - 下見以外で `--confirm` を省くと、対話できなければ 1 を返す。端末で確認中の ID 不一致・空入力・Esc・Ctrl-C は、変更せず 0 で終わる（2 節冒頭）。`--dry-run --json` ではパス、Seed 名、リンク・リースの状態、`force` と `drop_backgrounds` の指定などを返す。
  - `reset` が実行できない対象（シンボリックリンク、Seed 欠損、背景を残す指定で `memory.db` 欠損）では、対話入力を求める前に `Persona::preview_reset` で失敗する。`--dry-run` はこの検査をせず、`--confirm` を併用したときは ID の一致だけは先に確かめる。
- 成功時は、`delete` は人格を消したかリンクだけを外したかを示し、`reset` は残した背景の数を共通と相手ごとに分けて示す。
- **使用中・リース中と `--force`。** 既定では、`memory.db` が使用中（`in_use`）のとき、または内省・まとめ・埋め込み・背景の知識抽出に有効なリースがあるときは拒む。知識抽出のリースは下見には表示せず、実行時に全相手と共通の背景を調べる。`--force` を付けると、使用中・リース中の検査を飛ばして実行する（ただし、背景を残す `reset` では背景を読むために `memory.db` の排他取得が必要であり、`in_use` のままでは実行できない）。使用中のプロセスがある状態で強制実行すると、相手側プロセスがエラーや不整合になりうる。
- **シンボリックリンク。** `<home>/personas/<id>` がシンボリックリンクのとき、`delete` はリンク自体だけを外し、リンク先の実体ディレクトリは消さない（リンク切れも外せる）。`reset` はシンボリックリンクに対しては `--force` を付けても拒む。
- **中断と後片付け。** Unix では `reset` 実行中の Ctrl-C（`SIGINT`）で取消しを伝える。`delete` / `reset` で仮の退避フォルダ（`.deleting-*` / `.resetting-<id>-*`）の削除に失敗した場合は、残ったパスをエラーに含めて知らせる。
- **背景の重複防止キー。** `reset` で背景を残したとき、`create` / `background add` で入れた背景は同じ文と時刻から再び重複防止キーが付くが、SDK から独自の `dedupe_key` を付けて保存した背景の独自キーは引き継がれない。

```sh
psynive-ops delete --persona aoi-trial-1 --dry-run
psynive-ops reset --persona aoi --dry-run
psynive-ops reset --persona aoi --drop-backgrounds --dry-run
```

**リセットの中断から復旧する。** `<home>/personas/.resetting-<id>-<uuid>` があり、リセット進行中と表示されたら、完了を待って再試行する。ロック取得後も本体がない場合は退避先を示して停止する。本体があれば利用を続けられる。残った退避先は自動では削除しない。

1. 対象を使う全プロセスを停止し、退避先と、存在すれば `<home>/personas/<id>` を別々にバックアップする。DB の付随ファイルを含めフォルダ単位で扱う。
2. 元のパスが空いていて、退避先が完全な旧人格と確認できた場合に限り、退避フォルダを元の名前 `<id>` に戻す。複数の候補がある場合や欠損がある場合は、確認済みのバックアップから復元する。
3. すでに `<id>` があれば上書きしない。公開済みの新しい人格を使う場合は、退避先を `personas` の外へ移して保管する。旧人格を選ぶ場合も先に新しい人格を別に保管する。両方の DB を混ぜない。
4. `inspect state` と `background ls` で Seed・版・背景を確認し、必要なら再度 `reset --dry-run` から始める。

下見で対象と残すデータを確認し、必要な操作だけを実行する。次の例は人格を削除する。

```sh
psynive-ops delete --persona aoi-trial-1 --confirm aoi-trial-1
```

Seed・設定・背景を残してリセットする場合は次を使う。

```sh
psynive-ops reset --persona aoi --confirm aoi
```

背景も削除する場合に限り、次を使う。

```sh
psynive-ops reset --persona aoi --drop-backgrounds --confirm aoi
```

### 2.9 覚え書きと過去の会話

```
psynive-ops note add --persona <人格の ID> [--home <家>] --partner <相手の ID> --text <本文> [--at <RFC3339>]
psynive-ops conversation import --persona <人格の ID> [--home <家>] --file <conversations.json>
```

相手の ID と会話の ID は英小文字、数字、`_`、`-` の 1〜40 文字とする。相手の ID に Seed の名前は使えない。本文は空白だけのもの、空文字、NUL を含むもの、1,048,576 文字を超えるものを受け付けない。時刻は Unix エポック以降の RFC 3339 形式で渡し、UTC のミリ秒で保存する。

`note add` は相手ごとの覚え書きを 1 件追加する。`--at` を省くと現在時刻を使う。

`conversation import` は過去の会話を経験として取り込む。ファイルは発言順の JSON 配列で、各要素は次の形にする。

```json
[
  {"partner_id":"alice","session_id":"s1","role":"partner","text":"おはよう","occurred_at":"2026-01-01T08:00:00+09:00"},
  {"partner_id":"alice","session_id":"s1","role":"persona","text":"おはようございます","occurred_at":"2026-01-01T08:00:01+09:00","dedupe_key":"s1-reply-1"}
]
```

- すべての欄は文字列で、`dedupe_key` だけを省略できる。余分な欄や重複するキーを拒み、全要素を検査してから保存する。
- `partner` は相手の発言として痕跡を作り、`persona` は人格の応答として保存する。会話の区切り（`session_id`）は証拠の数え方に影響する（[Core の仕様](../core/spec.md)の 7）。
- 重複防止キーは同じ相手の両話者で共有する。省略すると、配列内の位置（0 から数えた添字）、相手、会話、話者、時刻、本文から作る。末尾への追記なら既存のキーは変わらない。本文の編集や途中への挿入、並べ替えでキーが変わると、取り込み済みの発言も別の発言として保存されうる。こうした変更を予定している場合は、最初から発言ごとに固有の `dedupe_key` を指定する。同じキーで本文などを変更すると競合し、上書きはできない。
- 途中で保存に失敗した場合、保存済みの分は残る。同じファイルを再実行しても、保存済みの発言は二重に保存しない。
- **忘却した発言を再び取り込むと、再保存される。** 再実行の前に、忘却した発言をファイルから除く。キーを自動生成していた場合、要素を除くと後続の添字が変わるため、後続の取り込み済みの発言も再送しないようにする。

### 2.10 モデルの設定

```
psynive-ops models show --persona <人格の ID> [--home <家>] [--json]
psynive-ops models set --persona <人格の ID> [--home <家>] --file <models.json> [--dry-run] [--json]
psynive-ops models enable <reflection|consolidation|vector|knowledge> --persona <人格の ID> [--home <家>] [--dry-run] [--json]
psynive-ops models disable <reflection|consolidation|vector|knowledge> --persona <人格の ID> [--home <家>] [--dry-run] [--json]
```

- `create --models` や `learn` で設定の JSON が読めない場合、[safe_error](../../crates/psynive-ops/src/models.rs) が構文・欄・型のエラーを共通の文面に置き換え、拒否したキーや値を表示しない。
- `show` は人格のフォルダの `models.json` を整形して表示する。なければ未設定と知らせる。API キーには `api_key_env` で環境変数名を指定する。環境変数の値は読み出さない。`api_key_env` が環境変数名の形式（`[A-Za-z_][A-Za-z0-9_]*`）に合わないときは、その値も `[redacted]` と表示する。`--json` では設定そのものを返し、未設定なら `null` を返す。表示時には `api_key` などの認証情報や、認証情報・クエリを含む URL を伏せる。
- `set`、`enable`、`disable` の `--dry-run` は実行時と同じ検査を行い、置換元と置換先、または変更する節と有効・無効の指定を示す。`models.json` は作成も更新もしない。`--json` を併用すると、`path`、`file`、`section`、`enabled` を含む下見を返す（該当しない項目は `null`）。下見の後は `--dry-run` を外して実行する。
- `set` は指定したファイルで設定全体を置き換える。埋め込みに送る材料は `vector.materials` の `conversation` と `background` で選ぶ（[Core の仕様](../core/spec.md)の 5.8.1）。
- `enable` と `disable` は指定した節の `enabled` をそれぞれ `true`、`false` にする。`models.json` や対象の節がない場合、または対象の節がオブジェクトでない場合は、設定を変えずに失敗する。
- どの操作でも JSON の構文と全階層のキーの重複を検査する。`set` は上記 4 節以外の最上位キーを拒み、設定全体を検査する。`enable` は対象の節だけを検査する。`disable` は対象がオブジェクトなら、設定値に誤りがあっても無効にできる。どちらも、対象外の節は未知のものも含めて値を変えずに残す。
- `set` は無効な節も含めて設定全体を、`enable` は対象の節を調べ、`url` または `base_url` に `[redacted]` が含まれる場合や、`api_key_env` が環境変数名の形式に合わない場合は拒む。`show` の出力を使う場合は、伏せられた値を元に戻してから適用する。
- 設定値の検査では、`create --models` と同じく有効な `reflection` と `consolidation` で Seed が `input_limit_bytes` に収まるかを確かめる。有効な `vector` と `knowledge` は Core の設定型で検査する。モデルは呼び出さない。
- 人格のフォルダの `models.json` がシンボリックリンクの場合、リンク先の有無にかかわらず書き込みを拒む。
- 同じフォルダに一時ファイル（Unix では権限 `0600`）を作り、書き込んで同期してから、名前を変えて一度に置き換える。検査に失敗した場合、元の設定は変わらない。

## 3. まだないもの

運用機能（`psynive-ops`）でまだないもの、使う場面で決めること、仕様を決めてまだ実装していないものである。

### 3.1 学びを回す時機と待機

**手で回すか、時刻を決めて回す。** `psynive-ops learn run`（2.2）は一巡ごとに終了する。会話の保存や背景の追加だけでは学びは始まらない。運用者が手で起動するか、定期的に回すなら外部のスケジューラで起動する。生成後の確定だけをやり直す待機は Core が担う。

以下は 1 時間ごとに人格 `aoi` の学びを起動する例である。いずれか 1 つを選び、実行ファイルと家の絶対パスを環境に合わせる。モデルのキーは、起動するプロセスが `models.json` の指定した環境変数から読めるようにする。

**launchd** では利用者の LaunchAgent の plist に次の項目を置く。

```xml
<plist version="1.0"><dict>
  <key>Label</key><string>local.psynive.learn.aoi</string>
  <key>ProgramArguments</key><array>
    <string>/usr/local/bin/psynive-ops</string><string>learn</string><string>run</string>
    <string>--persona</string><string>aoi</string><string>--home</string><string>/Users/me/.psynive</string>
    <string>--deadline-secs</string><string>600</string>
    <string>--wait-in-use</string><string>60</string>
  </array>
  <key>StartInterval</key><integer>3600</integer>
</dict></plist>
```

**systemd** では同名のサービスとタイマーを利用者用に用意し、`systemctl --user enable --now psynive-learn.timer` でタイマーを有効にする。ログアウト中も利用者のタイマーを動かすには、必要に応じて `loginctl enable-linger <ユーザー名>` を実行する。サービス停止時には `KillSignal=SIGINT` で `learn` に取消しを伝える。

```ini
# psynive-learn.service
[Service]
Type=oneshot
KillSignal=SIGINT
ExecStart=/usr/local/bin/psynive-ops learn run --persona aoi --home /home/me/.psynive --deadline-secs 600 --wait-in-use 60
```

```ini
# psynive-learn.timer
[Timer]
OnCalendar=hourly
[Install]
WantedBy=timers.target
```

**cron** では利用者の crontab に次の行を加える。

```cron
0 * * * * /usr/local/bin/psynive-ops learn run --persona aoi --home /home/me/.psynive --deadline-secs 600 --wait-in-use 60
```

- 決めること: 独自のハーネスでいつ学びを回すか。ホストのモデルで回す入口（材料を作り、返答を適用する）は SDK にある（[Core の仕様](../core/spec.md)の 5.4 と 5.9）。
- `vector` と `knowledge` の API 障害の再試行方針は、共通背景 Scope での競合を踏まえて決める。
- 複数プロセス向けの実行権貸出し（リース）は、人格単位で Core に実装済みである（`reflection` / `consolidation` 共用、`vector` は独立。同一人格内の複数相手の同時生成は、要るとわかるまで作らない。[Core の設計判断](../core/decisions.md)の 4・6）。
