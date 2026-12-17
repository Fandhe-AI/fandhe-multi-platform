# fandhe

fandhe-multi-platform の入口 crate です。Rust で書いた 1 つのアプリを、iOS・Android・macOS・Windows・Linux・Web で動かします。
使う端末機能を feature で選びます（一覧は `Cargo.toml` の `[features]`）。

```toml
[dependencies]
fandhe = { version = "0.3", features = ["network-status"] }
```

- 作り方: [はじめてのアプリ](https://github.com/Fandhe-AI/fandhe-multi-platform/blob/main/docs/guide/getting-started.md)
- 実行と配布の CLI: [cargo-fandhe](https://crates.io/crates/cargo-fandhe)
- 破壊的変更の扱い: v1 前は minor（`0.3` → `0.4`）で入れます。[版と互換性の方針](https://github.com/Fandhe-AI/fandhe-multi-platform/blob/main/docs/architecture/versioning-policy.md)、
  [CHANGELOG](https://github.com/Fandhe-AI/fandhe-multi-platform/blob/main/CHANGELOG.md)

ライセンスは MIT か Apache-2.0 の選択です。
