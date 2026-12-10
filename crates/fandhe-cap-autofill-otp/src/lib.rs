//! autofill-otp の機能 crate（REQ-21 / TASK-21.4）。入力欄へ「ワンタイムコード」のヒントを付ける。
//!
//! 呼び出し元は `fandhe-gallery` の `screens/registry.rs`（`autofill_otp_effect`）と、DOM 出力の `fandhe-web-dom`（同名の wasm32 版
//! effect を `mount_with_effect` に渡す）。
//! iOS は描画層の `fandhe_runtime::HostView::set_text_input_hint` へ委譲する（C ABI は持ち込まない）。
//! Android は本 crate の `android.rs` が JNI で受け皿 View（`android/java`）へヒントと編集中の欄を渡し、
//! 受け皿が OS から受けた値を GameTextInput の状態バッファへ書く。
//! 他は `Unsupported`（`#[fandhe::main]` の Web も）。Web の実装は `web.rs` で、動くのは DOM 出力の画面だけ（理由は `contract` の「Web（wasm32）」）。
//! 守る範囲は世代照合・値を外へ出さないこと・未対応を成功と表示しないこと、守らない範囲は OS が候補を出すか・複数タブ（`contract` の doc を参照）。
//!
//! 契約（`contract`）・失敗の種類（`error`）・effect ドライバ（`driver`）・OS 実装を 1 つに集める。
//! 画面の状態型を参照してよいのは `driver` だけ。入口 `pub fn platform_autofill_otp()` は状態型に依存しないため、
//! フレームワークの外のアプリも使える。

// unsafe は Android の JNI エクスポート（`android.rs` の `nativeOnAutofill`）に限る。Android だけ deny へ緩める。
#![cfg_attr(not(target_os = "android"), forbid(unsafe_code))]
#![cfg_attr(target_os = "android", deny(unsafe_code))]

// 純関数は native からもテストできるよう test でも組む（JNI の部分は android だけ）。
#[cfg(any(target_os = "android", test))]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
mod android;
mod contract;
pub mod driver;
mod error;
// 純関数は native からもテストできるよう test でも組む（ブラウザに触れる部分は内側の `mod browser` だけ wasm32）。
#[cfg(any(target_arch = "wasm32", test))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
mod web;

pub use contract::*;
pub use driver::platform_autofill_otp;
// `driver` の項目を crate 直下の名前でも参照できるようにする。
#[allow(unused_imports)]
pub(crate) use driver::*;
pub use error::AutofillOtpError;
