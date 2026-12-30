# 版と互換性の方針

対応: REQ-21 / TASK-21.6、Issue #1224。変更の記録は [CHANGELOG.md](../../CHANGELOG.md) にあります。

利用者が更新してよいかを版の番号と CHANGELOG で判断できるように、版の上げ方と破壊的変更の扱いを決めます。
0.3.0 から crates.io に公開しています。公開と 1.0 への移行は人が判断します（#1227）。
公式で保証する機能の範囲は `capability-support-tiers.md` の §2 にあり（#1221）、本書では扱いません。

## 1. 0.x の間の決まり

- workspace の全 crate の版をそろえます（公開しない crate も含む）。1 つの crate だけを変えたときも全部を上げます。
  そろっていることは `scripts/audit/verify-package.sh` が CI で確かめます
- 版は `0.<minor>.<patch>` です。Cargo は `0.2` の指定で `0.2.x` を選び、`0.3.0` へは自動で上げません

| 変更 | 上げる桁 |
| --- | --- |
| 破壊的変更（2 節） | minor |
| 互換を保つ追加・不具合の直し | patch |

- 版は PR ごとには上げません。`main` に入った変更は CHANGELOG の `[Unreleased]` に積み、版を区切るときにまとめて上げます。
  破壊的変更が 1 つでもあれば minor です
- 利用者は、fandhe の crate をすべて同じ `0.<minor>` で指定します（例: `fandhe` と直接依存に足した `fandhe-cap-*`）。
  違う minor が混ざると `fandhe-runtime` が 2 つ解決され、起床や片付けが届きません
  git で依存するときは、全部を同じ `rev` にします
- `cargo fandhe` も、アプリが使う crate と同じ `0.<minor>`（git なら同じ `rev`）を入れます

## 2. 破壊的変更

利用者が手を入れないとビルドが通らない、または動作が変わってしまう変更です。0.x の間は minor で入れてよく、
古い書き方を互換用に残す義務はありません。
保存済みのデータは、読み替える処理か移行手順を付けます。

| 対象 | 破壊的変更の例 |
| --- | --- |
| Rust の公開 API | 削除・改名・引数や戻り値の型の変更、`#[non_exhaustive]` の無い enum への変種の追加（[Cargo の SemVer の基準](https://doc.rust-lang.org/cargo/reference/semver.html)に従う） |
| `fandhe` の feature | feature 名の削除・改名 |
| 機能の宣言（`[package.metadata.fandhe]`） | 欄の削除・意味の変更。欄の追加も含む（古い `cargo fandhe` は知らない欄をエラーにするため） |
| `cargo fandhe` | 命令・オプション・アプリ設定の欄の削除や意味の変更 |
| 保存済みのデータ | 前の版で保存した値を読めなくする変更 |
| 対応環境 | 対応する Rust の最低版（2.3 節）、OS の最低版の引き上げ |

### 2.1 互換を約束しないもの

次は minor を待たずに変えることがあります。ただし 2.2 節は守ります。

- `#[doc(hidden)]` の項目と `fandhe::__private`
- `fandhe-device` と、機能 crate の `driver`（カタログの画面用）
- `publish = false` の crate
- 表示する文言・ログ・`cargo fandhe gen` の出力の細部（並び順・空白など）

### 2.2 同じ minor の中で patch が混ざっても動くこと

`cargo update -p` などで、利用者の手元では `fandhe 0.2.0` と `fandhe-macros 0.2.1` のような組み合わせが起きます。
patch では、どの組み合わせでもビルドできて動くことを保ちます。保てない変更は、2.1 節の項目でも minor にします
（例: `#[fandhe::main]` の生成コードが、`fandhe::__private` に足した関数を呼ぶようにする変更）。

宣言の形式に独自の版番号は付けません。同じ `0.<minor>` の中で形式が変わらないため、crate の版で足ります。

### 2.3 Rust の最低版

最低版は 1.88 です。egui 0.33・wgpu 27 が 1.88 を求めるため、これより下げられません。
値はルートの `Cargo.toml` の `rust-version` にあり、全 crate が継ぎます。開発に使う版（`rust-toolchain.toml`）とは別です。

`scripts/audit/check-msrv.sh` が CI の `cargo clippy` ジョブで、この版でビルドできることを確かめます（Linux）。
ほかの OS のコードは、最低版に無い標準ライブラリの API を使っていないことを clippy が確かめます。

## 3. 破壊的変更の入れ方

1. 移行先のある公開 API を消すときは、できれば先に `#[deprecated]` を付けて移行先を書き、次の minor で消します。
   型の変更など両方を残せないものは、すぐ変えてかまいません
2. コミットと PR のタイトルの type に `!` を付けます（例: `feat(core)!: ...`）
3. 同じ PR で CHANGELOG に、何が壊れるかと移行手順を書きます

## 4. CHANGELOG の形式

全 crate で版をそろえるので、ファイルはルートの `CHANGELOG.md` 1 つです。

- 見出しは「版 → 変更 1 件 → 種類」の 3 段です。新しいものを上に書きます
- 変更の見出しには要約と issue か PR の番号を書き、破壊的変更を含むなら「破壊的変更:」で始めます
- 種類は「破壊的変更」「移行手順」「追加」「変更」「非推奨」「修正」「セキュリティ」から要るものだけを使います
- 書くのは利用者のコード・設定・ビルド・動作に効く変更です。内部の整理・CI・開発用の文書は書きません

```markdown
### 破壊的変更: 傾きの失敗に「まだ値が無い」を足す（#1522）

#### 破壊的変更

- `TiltMotionError` に `NoReading` を足した。網羅 `match` はコンパイルが壊れる

#### 移行手順

1. `match` に `TiltMotionError::NoReading` の腕を足す
```

## 5. 版の区切り方

1. 次を新しい版に書き換えます
   - 全 crate の `Cargo.toml` の `version` と、ルートの `Cargo.toml` の `[workspace.dependencies]` の版
   - 機能 crate のひな型（`scripts/device/migrate-capability.mjs`）と、`crates/fandhe/src/lib.rs` の依存の例
2. `Cargo.lock` を更新し、`scripts/audit/verify-package.sh` を通します
3. CHANGELOG の `[Unreleased]` の中身を `## [<版>] - <日付>` へ移し、空の `[Unreleased]` を残します

版を区切ることと crates.io への公開は別です。公開は人が判断し、手元で `scripts/release/publish-crates.sh` を流します。

1. 版を区切ったコミットに tag を打ち、そのコミットで流します。止まって流し直すときも同じコミットのままにします
2. 先に `--dry-run` を流し、「公開済み」に出る crate が想定どおりかを確かめます。初回なら 0 件です。
   同じ名前を他人が持っていると、途中で止まって半分だけ公開された状態になります
3. 依存の下から流れます。新しい crate の公開の上限（429）に当たると待って同じ crate をやり直し、
   ほかの失敗で止まったら直して同じコマンドで続きから流します

## 6. 1.0 以降の案

決定ではなく案です。移行するかと時期は人が判断します。

- `fandhe-runtime` の契約（完了通知・要求の追跡・片付けの登録）を安定させ、破壊的変更を major でだけ入れます。
  機能 crate と第三者の機能が共有する土台で、2 つの major に分かれると動かないためです。
  同じく全体で 1 つに解決される必要がある `fandhe-platform-*` も同じ扱いにします
- 機能 crate（`fandhe-cap-<id>`）は別々に版を上げます。1 つの OS の API の変化で、全 crate を上げずに済みます
- 決めることが残ります
  - `fandhe` は機能 crate の型を `fandhe::<stem>` で再公開するため、機能 crate の major を上げると `fandhe` の破壊的変更になります
  - 版がそろっていることの検査（`verify-package.sh`）を、組み合わせの検査に置き換えます
  - 機能の宣言の形式と `cargo fandhe` の互換を、crate の版とは別に約束する必要があります
