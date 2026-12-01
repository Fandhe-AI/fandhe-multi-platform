//! http-request（HTTP の送信。`GET`・`POST`・`PUT`・`PATCH`・`DELETE`）の機能 crate（REQ-21、Issue #1483）。
//!
//! 契約の正は docs/architecture/http-request.md。http-get（固定 URL への `GET`、2xx 以外は失敗）を広げず別の機能にした
//! （同 §2）。2xx 以外の状態コードと本文もアプリへ返し、認証のトークンを載せた要求を送る。
//! 今あるのは契約（`contract`: [`Method`]・[`Request`]・[`Response`]・[`HttpRequest`]）・送る前の検証・失敗の種類
//! （`error`: [`HttpRequestError`]）・機能宣言（`Cargo.toml`）。ネイティブの送信・非同期の入口（begin / poll / discard）・
//! Web の `fetch` は同 §13 の 2 本目以降で入る。
//!
//! 守る範囲: 送る前に URL・ヘッダ・本文を全 OS で同じ規則で検証し、外れたら通信しないこと。ヘッダの値・本文・
//! URL の userinfo とクエリを `Debug` とエラー文に出さないこと（同 §6）。
//! 守らない範囲: 宛先のサーバーの正しさ・冪等性、宛先を利用者の入力で決めるアプリの SSRF（同 §11）。

#![forbid(unsafe_code)]

mod contract;
mod error;

pub use contract::*;
pub use error::HttpRequestError;
