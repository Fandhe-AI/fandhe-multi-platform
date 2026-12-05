//! 状態アクセス層の入口（REQ-13 / TASK-13.1、AI 型安全 DSL の一部）。
//!
//! `ui` モジュールが個別に持つ状態アクセス用の関数ポインタ表記を、状態管理レイヤ
//! 共通の型として集約する。読み取り側 `fn(&S) -> T`（[`ReadFn`] / [`ReadAccessor`]）と
//! 書き込み側 `fn(&mut S, T)`（[`WriteFn`] / [`WriteAccessor`]）を提供する。
//!
//! `ReadFn` / `ReadAccessor` / `WriteAccessor`（および `ui` モジュールの
//! `Screen::button` / `Screen::list` / `Node::TextField`）が、環境をキャプチャする
//! クロージャをコンパイル段階で拒否することは、`crates/fandhe-core/tests/compile_fail.rs`
//! の trybuild ベース compile-fail 網羅検証スイートで固定している。
//!
//! `ui` モジュール側の `Node::TextField::get` / `Node::List::expand` / `Node::TextField::set`
//! は [`ReadFn`] / [`WriteFn`] を関数ポインタ表記として使う。
//! PoC-6（`docs/spec/03-poc/ai-optimization/dsl/src/lib.rs`）との API 面・挙動の整合は
//! ユニットテスト（`tests/poc6_alignment.rs`）で確認している。
//!
//! 型定義層に加えて、「イベント発生 → 状態 `S` の更新 → 再描画判定」の配線を
//! [`store::Event`] / [`store::StateStore`] として提供する。こちらは `ui` の公開 API
//! （`ui::click_button` 等）を呼ぶ側で、依存方向は `state` → `ui`（型定義のみの
//! `read` / `write` とは異なる）。
//!
//! `ui::Node::VirtualList::item`（`docs/architecture/list-virtualization-architecture.md`
//! §3.3）は [`read::ReadIndexedFn`] を使う。[`ReadFn`] とは引数の個数が異なり代入互換ではない。

mod read;
mod store;
mod write;

pub use read::{ReadAccessor, ReadFn, ReadIndexedFn};
pub use store::{Event, StateStore, WidgetValue};
pub use write::{WriteAccessor, WriteFn};
