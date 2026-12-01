//! http-request（HTTP の送信。`GET`・`POST`・`PUT`・`PATCH`・`DELETE`）の機能 crate（REQ-21、Issue #1483）。
//!
//! 契約の正は docs/architecture/http-request.md。http-get（固定 URL への `GET`、2xx 以外は失敗）を広げず別の機能にした
//! （同 §2）。2xx 以外の状態コードと本文もアプリへ返し、認証のトークンを載せた要求を送る。
//! 中身は契約（`contract`: [`Method`]・[`Request`]・[`Response`]・[`HttpRequest`]）・送る前の検証・失敗の種類
//! （`error`: [`HttpRequestError`]）・ネイティブの送信（`native`: `ureq`）・Web の送信（`web`: `fetch`）・非同期の入口
//! （`requests`: [`begin_http_request`]・[`poll_http_request`]・[`discard_http_request`]、同 §7）・カタログの画面の effect ドライバ
//! （`driver`。画面の状態型を参照してよいのはここだけ）・機能宣言（`Cargo.toml`）。
//! Web（wasm32）は非同期の入口だけで、同期の入口は `Unsupported` を返す（同 §8）。
//!
//! 守る範囲: 送る前に URL・ヘッダ・本文を全 OS で同じ規則で検証し、外れたら通信しないこと。ヘッダの値・本文・
//! URL の userinfo とクエリを `Debug` とエラー文に出さないこと（同 §6）。
//! 守らない範囲: 宛先のサーバーの正しさ・冪等性、宛先を利用者の入力で決めるアプリの SSRF（同 §11）。

#![forbid(unsafe_code)]

mod contract;
pub mod driver;
mod error;
#[cfg(not(target_arch = "wasm32"))]
mod native;
mod requests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod test_server;
#[cfg(target_arch = "wasm32")]
mod web;

pub use contract::*;
pub use error::HttpRequestError;
pub use requests::{begin_http_request, discard_http_request, poll_http_request, shutdown};
