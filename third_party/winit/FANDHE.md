# fandhe が取り込んだ winit 0.30.13

crates.io で公開された winit 0.30.13 をそのまま取り込み、fandhe の修正を別のコミットで重ねたもの。
ルートの `Cargo.toml` の `[patch.crates-io]` で、この workspace の winit をここへ差し替える。

## 出どころ

- crates.io の `winit-0.30.13.crate` を展開したもの（`.cargo-ok` だけ除いた）
- 上流のコミットは `.cargo_vcs_info.json` の `sha1`（rust-windowing/winit）
- fandhe の修正は、このファイルと取り込みのコミットより後のコミットにだけある。
  `git log -- third_party/winit` の最初のコミットとの差分が、fandhe の修正のすべて

## 効く範囲

- `[patch]` は workspace のルートでしか読まれない。crates.io・git から fandhe を使う外のアプリのビルドには届かない
- workspace の `exclude` に入れてあるので、`--workspace` の clippy・fmt・test には入らない

## 当てている修正

### iOS: `Resumed` を前面へ出る時点で出す（#2162）

- 場所: `src/platform_impl/ios/event_loop.rs`（`fandhe:` で始まるコメントの箇所）
- 困りごと: 0.30 は `Resumed` を didBecomeActive でしか出さない。eframe は `Resumed` で窓と描画面を作るため、
  scene 型のアプリでは最初の描画が scene の活性化まで約 150 ms 待たされる
- 直し方: willEnterForeground でも `Resumed` を出し、didBecomeActive では出し済みなら出さない。
  活性化しないまま背面へ戻ったときは didEnterBackground で `Suspended` を出して閉じる
- 前提: 背面での起動では willEnterForeground が来ないので、背面で窓と描画面を作らない
- 外す条件: 上流 0.31 系は didFinishLaunching の直後に `can_create_surfaces` を出す（rust-windowing/winit#3765）。
  eframe が winit 0.31 以降へ上がったら、この取り込みごと外す
