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

なし（取り込みだけ）。
