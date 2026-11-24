//! 物・サービスの決済シート（Payment Request API + Google Pay、TEST 環境）の抽象
//! （Phase 11 の拡充ループ、親 #114、Issue #541）。
//!
//! 範囲は「Google Pay の TEST 環境で固定金額の決済シートを出し、結果を返す」まで。**実決済はしない**。
//! PSP 連携は範囲外。画面（`fandhe_core::screens::payment_request`、端末依存ゼロ）へは
//! 本 crate の effect ドライバ（`driver.rs`）が写像する。
//! Web（`web.rs`、#1510）は wasm で [`PaymentSheet`]（ブロッキング）を呼べないため trait を実装せず、
//! const と [`outcome_from_dom_error`] を使って Promise を begin / poll / discard で返す（下の「Web（wasm32）」）。
//! Android（Issue #1130 の骨格、実装は #1131、`android.rs`）は Google Pay API（TEST 環境）のコールバック型のため
//! [`PaymentSheet`] を実装せず、`driver.rs` の pull 型 bridge から Android 用 const と
//! [`outcome_from_android_result`] を共有する。iOS・macOS は対応表で保留、Windows は非対応のため配線しない。
//!
//! # 課金を起こさない設計
//!
//! 1. 支払い方法と金額は本モジュールの const だけに固定し、画面・外部入力から組み立てない
//! 2. 本番環境を表す enum 値・設定項目を作らない
//! 3. 返ったトークン（`response.details`）は読まずに捨て、`complete("success")` だけを呼ぶ。
//!    画面・console・storage・ネットワークに出さない（契約表 8）
//! 4. const に `TEST` と `example` が含まれ `PRODUCTION` と `merchantId` キーが含まれないことをテストで固定する
//! 5. Android は環境を Java の `WalletOptions` で `ENVIRONMENT_TEST` に固定し、`PaymentData.toJson()` を読まない。
//!    要求 JSON は本モジュールの const だけを JNI で渡し、Java 側に複製しない（契約表 5・8）
//!
//! # 結果の種類（[`PaymentOutcome`]）
//!
//! | 状況 | 返す値 |
//! |---|---|
//! | テスト環境で承認された | `Ok(TestAuthorized)`（決済の成立ではない） |
//! | 利用者の取り消し・`abort()`（`AbortError`） | `Ok(Cancelled)` |
//! | 支払い方法なし・secure context 外・iframe・ユーザー操作外 | `Err(Unsupported("payment_request"))` |
//! | `NotAllowedError`・`InvalidStateError`・入力不正・未知のエラー | `Ok(Failed)` |
//! | `can_make_payments` が使える / 使えない | `Ok(true)` / `Ok(false)` |
//!
//! Android の追加分（bridge が写像する）:
//!
//! | 状況 | 返す値 |
//! |---|---|
//! | GMS が使えない（`isGooglePlayServicesAvailable` が SUCCESS 以外。更新ダイアログは出さない） | `Err(Unsupported)` |
//! | `isReadyToPay` が false | 確認は `Ok(false)`、決済は `Err(Unsupported)` |
//! | `isReadyToPay` の Task 失敗 | `Err(Internal)`（「使えない」へ畳まない、契約表 6） |
//! | `RESULT_OK` かつ `PaymentData` あり | `Ok(TestAuthorized)` |
//! | `RESULT_OK` で `PaymentData` が null | `Ok(Failed)`（結果の欠落を成功にしない） |
//! | `RESULT_CANCELED` | `Ok(Cancelled)` |
//! | `AutoResolveHelper.RESULT_ERROR`・未知のコード | `Ok(Failed)` |
//!
//! # 三値の報告先（契約表 10）
//!
//! 利用者の取り消しと `abort()` は API がどちらも `AbortError` で返し区別できない。両方を `Cancelled`
//! とし失敗にしない。未知のエラー名は成功へ畳まず `Failed` にする。
//!
//! # 期限・ライフサイクル（契約表 1・3）
//!
//! アプリ側の期限は掛けない（利用者操作の UI のため）。Web はマウント破棄・`pagehide`・公開入口の discard で `abort()` し、
//! 古い世代の完了は画面の世代照合で捨てる。`show()` はユーザー操作の有効期間内に呼ぶ必要がある。
//!
//! Android も期限は掛けない。決済シートは別 Activity で自アプリの `onPause` / `onStop` を起こすため、
//! それらでは取り消さない。決済シート起動後の Activity 再生成では要求 id を残し、結果は新しい
//! helper が 1 度だけ届ける（その間の新しい要求は失敗で断る）。シート起動前の破棄と終了による破棄は、中断として失敗を
//! 1 度だけ届ける。`reset_pending_tracking()` が待ち手を先に戻した場合、旧要求の結果は request_id の不一致で捨てる。
//! プロセス死をまたぐ結果は破棄する。決済シートが結果を一度も返さない間は、後続の要求が失敗で断られ続ける。
//!
//! # スレッド（Android）
//!
//! Java の Task listener / ActivityResult callback は main thread で受け、JNI で request_id 付きの結果を返す。
//! Rust の UI スレッドは OS を待たない。
//!
//! # 守る範囲 / 守らない範囲（契約表 11）
//!
//! 守る: 1 マウント内の要求と完了の順序、嘘の成功の禁止、課金できるトークンを作らないこと。
//! 守らない: 利用者の取り消しとアプリの中断の区別、複数タブ。
//!
//! Android も同じ範囲を守り、再生成時の要求の引き継ぎ・中断の失敗通知とトークンを読まない・出さないことを加える。
//! 守らない: プロセス死をまたぐ結果、GMS の Task が返らない場合の処理中表示、複数プロセス。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1510）の契約。
//! Payment Request API は Promise を返すため `platform_payment_request()` は wasm32 でも [`UnsupportedPaymentSheet`]。
//!
//! - 入口: 既存の `start_payment_check` / `start_payment` / `poll_payment` の wasm32 分岐（Android と同じ関数・同じ規則）と、
//!   新しい `discard_payment(id)`。start は `new PaymentRequest(`[`METHOD_DATA_JSON`]`, `[`DETAILS_JSON`]`)` を作り、
//!   `canMakePayment()` / `show()` を同期で呼んでから戻る（`show()` は transient activation を要するため前に `await` を挟まない）。
//!   進行中・未取得の要求があれば `None`。開始の失敗（secure context でない・`PaymentRequest` が無い・構築や呼び出しの同期例外）も
//!   id を返し、[`poll_payment`](crate::poll_payment) が結果として 1 度だけ返す（今の start と同じ）
//! - 結果: 確認は `canMakePayment()` の `true` → `Available`、`false` → `Unsupported`。決済は承認後に `complete("success")` が
//!   解決したときだけ `TestAuthorized`（決済の成立ではない）。確認の reject は `NotSupportedError`・`SecurityError` →
//!   `Unsupported`、それ以外（`AbortError` を含む）→ 失敗（調べ損ねを成功にも取り消しにも畳まない）。決済の reject は
//!   [`outcome_from_dom_error`] で写し、`AbortError` → `Cancelled`、`NotSupportedError`・`SecurityError` → `Unsupported`、
//!   `complete` の失敗・その他 → 失敗（固定文言）。上の「課金を起こさない設計」は
//!   そのまま守る（`response.details` を読まない。const 以外から要求を組み立てない）
//! - 画面 effect（DOM 出力の `payment_request`）と同じ `bridge::SLOT` を使う。どちらかが進行中・公開側の結果が未取得の間の start は
//!   `None`、画面は失敗を表示する。画面どうしも同じ slot を使うため、同じページの 2 つ目の画面の要求は busy で失敗の文言になる
//!   （移す前はマウントごとに独立していた）。期限は張らない
//! - `discard_payment(id)` は公開入口の現在の要求のときだけ `true` を返して記録を捨て、決済シートなら `abort()` する（取り消せる
//!   操作のため。`consumer-app-structure.md` 8.2 節）。Promise が確定するまで次の start は `None` で、確定した結果は id で照合して捨てる。
//!   取り消しが間に合わず承認された要求も `complete("success")` でシートを閉じてから結果を捨てる（未確定。課金は上の設計で起きない）。
//!   wasm32 以外は `false`（Android は記録を捨てる手段を持たず、OS の結果が届くまで待つ）
//! - `pagehide`（bfcache 退避を含む）は画面・公開入口とも進行中の決済シートを `abort()` し、公開側の poll は `Cancelled` を返す。
//!   画面のマウント破棄は画面の要求だけを取り消す（移す前と同じ）

use crate::error::PaymentRequestError;

/// 対応する支払い方法の識別子（Google Pay）。
pub const SUPPORTED_METHOD: &str = "https://google.com/pay";

/// `new PaymentRequest(...)` の第 1 引数（methodData 配列）。Google 公開のテスト用サンプル値だけを持つ。
pub const METHOD_DATA_JSON: &str = r#"[{"supportedMethods":"https://google.com/pay","data":{"environment":"TEST","apiVersion":2,"apiVersionMinor":0,"merchantInfo":{"merchantName":"fandhe demo"},"allowedPaymentMethods":[{"type":"CARD","parameters":{"allowedAuthMethods":["PAN_ONLY","CRYPTOGRAM_3DS"],"allowedCardNetworks":["MASTERCARD","VISA"]},"tokenizationSpecification":{"type":"PAYMENT_GATEWAY","parameters":{"gateway":"example","gatewayMerchantId":"exampleGatewayMerchantId"}}}]}}]"#;

/// `new PaymentRequest(...)` の第 2 引数（details）。1 円の固定金額。
pub const DETAILS_JSON: &str =
    r#"{"total":{"label":"テスト商品","amount":{"currency":"JPY","value":"1"}}}"#;

/// Android 用 `IsReadyToPayRequest.fromJson` の入力。Web の [`METHOD_DATA_JSON`] と同じカード条件で、
/// 金額・加盟店・トークン化は持たない。
pub const ANDROID_IS_READY_TO_PAY_JSON: &str = r#"{"apiVersion":2,"apiVersionMinor":0,"allowedPaymentMethods":[{"type":"CARD","parameters":{"allowedAuthMethods":["PAN_ONLY","CRYPTOGRAM_3DS"],"allowedCardNetworks":["MASTERCARD","VISA"]}}]}"#;

/// Android 用 `PaymentDataRequest.fromJson` の入力。TEST 固定・1 円・`merchantId` なし。
pub const ANDROID_PAYMENT_DATA_REQUEST_JSON: &str = r#"{"apiVersion":2,"apiVersionMinor":0,"merchantInfo":{"merchantName":"fandhe demo"},"allowedPaymentMethods":[{"type":"CARD","parameters":{"allowedAuthMethods":["PAN_ONLY","CRYPTOGRAM_3DS"],"allowedCardNetworks":["MASTERCARD","VISA"]},"tokenizationSpecification":{"type":"PAYMENT_GATEWAY","parameters":{"gateway":"example","gatewayMerchantId":"exampleGatewayMerchantId"}}}],"transactionInfo":{"totalPriceStatus":"FINAL","totalPrice":"1","currencyCode":"JPY","countryCode":"JP"}}"#;

/// 決済シートの結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentOutcome {
    /// テスト環境で承認されただけで、決済の成立は意味しない。トークンは破棄していて課金は無い。
    TestAuthorized,
    /// 利用者の取り消し、またはアプリの `abort()`（区別できない）。
    Cancelled,
    /// 失敗（権限・状態・入力不正・未知のエラー）。
    Failed,
}

/// DOM 例外名（Web の `DOMException.name`）を結果へ写す SSOT。どの名前も `TestAuthorized` にならない。
pub fn outcome_from_dom_error(name: &str) -> Result<PaymentOutcome, PaymentRequestError> {
    match name {
        "AbortError" => Ok(PaymentOutcome::Cancelled),
        "NotSupportedError" | "SecurityError" => Err(PaymentRequestError::Unsupported),
        _ => Ok(PaymentOutcome::Failed),
    }
}

/// Android の `onActivityResult` 相当の結果を写す SSOT。`result_code` は `Activity.RESULT_OK` = -1・
/// `RESULT_CANCELED` = 0。`has_payment_data` は `PaymentData` が null でないか。
/// `TestAuthorized` になるのは「`RESULT_OK` かつデータあり」だけで、それ以外（欠落・未知のコードを含む）は成功にしない。
pub fn outcome_from_android_result(result_code: i32, has_payment_data: bool) -> PaymentOutcome {
    match (result_code, has_payment_data) {
        (-1, true) => PaymentOutcome::TestAuthorized,
        (0, _) => PaymentOutcome::Cancelled,
        _ => PaymentOutcome::Failed,
    }
}

/// 決済シートを出す。実装は OS ごとに持たず、現状は [`UnsupportedPaymentSheet`] のみ
/// （Android 以外のネイティブの `driver.rs` が使う。Android は pull 型 bridge）。
pub trait PaymentSheet: Send + Sync {
    /// 支払いに使えるかを調べる。`Ok(false)` は使えない、非対応環境は `Err(Unsupported)`。
    fn can_make_payments(&self) -> Result<bool, PaymentRequestError>;
    /// 決済シートを出して結果を返す。使えない環境では `Err(Unsupported)`。
    fn request(&self) -> Result<PaymentOutcome, PaymentRequestError>;
}

/// 非対応 OS 用。常に `Unsupported` を返し、成功を作らない。
pub struct UnsupportedPaymentSheet;

impl PaymentSheet for UnsupportedPaymentSheet {
    fn can_make_payments(&self) -> Result<bool, PaymentRequestError> {
        Err(PaymentRequestError::Unsupported)
    }
    fn request(&self) -> Result<PaymentOutcome, PaymentRequestError> {
        Err(PaymentRequestError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn keys(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    out.push(k.clone());
                    keys(x, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| keys(x, out)),
            _ => {}
        }
    }

    #[test]
    fn consts_are_test_only_fixed_values() {
        let m: Value = serde_json::from_str(METHOD_DATA_JSON).unwrap();
        let d: Value = serde_json::from_str(DETAILS_JSON).unwrap();
        assert_eq!(m[0]["supportedMethods"], SUPPORTED_METHOD);
        assert_eq!(m[0]["data"]["environment"], "TEST");
        let p =
            &m[0]["data"]["allowedPaymentMethods"][0]["tokenizationSpecification"]["parameters"];
        assert_eq!(p["gateway"], "example");
        assert_eq!(p["gatewayMerchantId"], "exampleGatewayMerchantId");
        assert_eq!(d["total"]["amount"]["currency"], "JPY");
        assert_eq!(d["total"]["amount"]["value"], "1");
        assert_eq!(d["total"]["label"], "テスト商品");
        assert!(!METHOD_DATA_JSON.contains("PRODUCTION") && !DETAILS_JSON.contains("PRODUCTION"));
        let mut ks = vec![];
        keys(&m, &mut ks);
        keys(&d, &mut ks);
        assert!(!ks.iter().any(|k| k == "merchantId"));
    }

    #[test]
    fn android_consts_are_test_only_fixed_values() {
        let ready: Value = serde_json::from_str(ANDROID_IS_READY_TO_PAY_JSON).unwrap();
        let pay: Value = serde_json::from_str(ANDROID_PAYMENT_DATA_REQUEST_JSON).unwrap();
        let web: Value = serde_json::from_str(METHOD_DATA_JSON).unwrap();
        let web_methods = &web[0]["data"]["allowedPaymentMethods"];
        assert_eq!(pay["allowedPaymentMethods"], *web_methods);
        assert_eq!(
            ready["allowedPaymentMethods"][0]["parameters"],
            web_methods[0]["parameters"]
        );
        let p = &pay["allowedPaymentMethods"][0]["tokenizationSpecification"]["parameters"];
        assert_eq!(p["gateway"], "example");
        assert_eq!(pay["transactionInfo"]["currencyCode"], "JPY");
        assert_eq!(pay["transactionInfo"]["totalPrice"], "1");
        for j in [
            ANDROID_IS_READY_TO_PAY_JSON,
            ANDROID_PAYMENT_DATA_REQUEST_JSON,
        ] {
            assert!(!j.contains("PRODUCTION"));
        }
        let mut ks = vec![];
        keys(&ready, &mut ks);
        keys(&pay, &mut ks);
        assert!(!ks.iter().any(|k| k == "merchantId"));
    }

    #[test]
    fn no_android_result_is_authorized_without_data() {
        assert_eq!(
            outcome_from_android_result(-1, true),
            PaymentOutcome::TestAuthorized
        );
        assert_eq!(
            outcome_from_android_result(-1, false),
            PaymentOutcome::Failed
        );
        assert_eq!(
            outcome_from_android_result(0, true),
            PaymentOutcome::Cancelled
        );
        assert_eq!(
            outcome_from_android_result(0, false),
            PaymentOutcome::Cancelled
        );
        for c in [1, 2, i32::MIN, i32::MAX] {
            for d in [true, false] {
                assert_eq!(outcome_from_android_result(c, d), PaymentOutcome::Failed);
            }
        }
    }

    #[test]
    fn no_dom_error_name_is_authorized() {
        for n in [
            "AbortError",
            "NotSupportedError",
            "SecurityError",
            "NotAllowedError",
            "InvalidStateError",
            "TypeError",
            "RangeError",
            "",
            "Whatever",
        ] {
            assert!(!matches!(
                outcome_from_dom_error(n),
                Ok(PaymentOutcome::TestAuthorized)
            ));
        }
        assert!(matches!(
            outcome_from_dom_error("AbortError"),
            Ok(PaymentOutcome::Cancelled)
        ));
        for n in ["NotSupportedError", "SecurityError"] {
            assert!(matches!(
                outcome_from_dom_error(n),
                Err(PaymentRequestError::Unsupported)
            ));
        }
        for n in ["NotAllowedError", "TypeError", "", "x"] {
            assert!(matches!(
                outcome_from_dom_error(n),
                Ok(PaymentOutcome::Failed)
            ));
        }
    }

    #[test]
    fn unsupported_is_never_success() {
        assert!(matches!(
            UnsupportedPaymentSheet.can_make_payments(),
            Err(PaymentRequestError::Unsupported)
        ));
        assert!(matches!(
            UnsupportedPaymentSheet.request(),
            Err(PaymentRequestError::Unsupported)
        ));
    }
}
