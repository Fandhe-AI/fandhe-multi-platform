//! 端末・アプリの真正性証明の抽象（対応表 `docs/device/capabilities/app-attest.json`）。
//!
//! 扱う範囲は「乱数の challenge を結び付けた証明データ（[`Proof`]）を 1 回取得し、種類とサイズだけを
//! 表示する」こと。Android は要求ごとに鍵を作って消し、常に Key Attestation の証明書チェーンを返す
//! （`AndroidKeyStore` の `setAttestationChallenge`、API 24 以上、GMS 不要）。iOS は App Attest
//! （`DCAppAttestService`）で 1 インストールに鍵を 1 つ持ち、最初の要求で attestation、以後は assertion を返す。
//! 証明データの検証・信頼の判断・サーバーとの通信は扱わない
//! （判断はサーバーの責務で、端末上では根や security level を解釈しない）。Android・iOS 以外は
//! `Unsupported` 固定（macOS・Windows・Web は対応表で no）。
//! 一発呼び出し型の同期 API で、呼び出し側（この crate の effect ドライバ（`driver`））は UI を止めない
//! ようワーカースレッドから呼ぶ。
//!
//! challenge の乱数は本クレートでは作らない。OS 層の CSPRNG（Android は Java の `SecureRandom`、iOS は `arc4random_buf`）を
//! [`AppAttest::fill_random`] 越しに使う（新しい依存は足さない）。
//!
//! # 契約
//!
//! - **成功**: 空でない証明データだけ（[`check_proof`]）。空のチェーン・0 バイトの証明書・空の assertion・
//!   上限超過は成功にしない。上限は切り詰めず失敗にする
//! - **鍵を捨てる約束**: 結果の鍵をサーバーが登録していない・拒んだ、または attestation をサーバーへ
//!   送れなかったときは、呼び出し側がその [`KeyNumber`] で [`AppAttest::discard_key`] を呼ぶ
//! - **失敗の区別**（写像表。iOS 欄は `docs/architecture/app-attest-ios.md` の 6 節）:
//!
//! | 状況 | Android | iOS | 返す値 |
//! | --- | --- | --- | --- |
//! | 非対応 | API 24 未満・Android 以外 | `isSupported` が `false`・`featureUnsupported` | `Unsupported` |
//! | challenge が不正 | — | `invalidInput` | `InvalidInput`（[`validate_challenge`]） |
//! | 鍵ストアの失敗 | 鍵の生成・取得の例外 | `invalidKey`・keyId の保存が読めない・結果の鍵が捨てられた | `Internal(`[`KEYSTORE`]`)` |
//! | 鍵を作る回数の上限 | — | 1 プロセスで 2 回を超える | `Internal(`[`KEY_LIMIT`]`)` |
//! | 空の結果 | チェーンが無い・空 | 空の attestation・assertion | `Internal(`[`EMPTY`]`)` |
//! | 上限超過 | 件数・合計バイト超過 | 合計バイト超過 | `Internal(`[`TOO_LARGE`]`)` |
//! | 期限切れ | Rust の期限 | Rust の期限（実行中の操作の待ちを含む） | `Internal(`[`TIMEOUT`]`)` |
//! | `serverUnavailable` | — | `DCError.serverUnavailable`（鍵を残し、次の要求で同じ鍵を attest し直す） | `Internal(`[`SERVER_UNAVAILABLE`]`)` |
//! | それ以外 | 他の例外 | 他のエラー（`unknownSystemFailure`・keyId を受け取れない を含む） | `Internal("app_attest")` |
//!
//! - **三値**（契約表 10）: 利用者の取り消し操作が無いため成功 / 失敗の 2 値
//! - **期限**（契約表 3）: 期限は Rust が持ち（[`ATTEST_DEADLINE`]）、OS 層には渡さない。起点は要求を
//!   観測した時の `Instant`（単調時計）。期限後に届いた成功は捨てる。期限後も OS の操作は
//!   走り切る。Android は finally で鍵を消し、iOS は完了を状態に反映する（渡せなかった attestation の鍵は捨てる）
//! - **並行性**（契約表 2）: 世代は画面が要求ごとに進め、完了は「処理中かつ同じ世代」のときだけ
//!   適用する。処理中の再押下は無視する
//! - **ライフサイクル**（契約表 1）: Android は Activity 再生成でドライバの記録を捨てる。全 OS で画面（`ProxyApp`）を離れたときも捨てる
//! - **資源の解放**（契約表 9）: Android は鍵を要求ごとに一意な名前で作り、成功・失敗・期限切れの全経路で消す。
//!   iOS は鍵を消す API が無いため、作る回数を 1 プロセスで 2 回までに抑える
//! - **秘密値**（契約表 8）: challenge・証明データ・鍵名・keyId をログ・画面・`Debug` に出さない
//!
//! # 守る範囲と守らない範囲（契約表 11）
//!
//! 守る範囲: 1 プロセス内での要求と完了の順序、嘘の成功の禁止、鍵エントリの解放（Android）、秘密値の非表示。
//! 守らない範囲: 取得した証明の信頼性（判断はサーバーの責務）、証明データの検証、
//! OS ごとの所要時間の差、期限後も OS の操作が走り切ること、複数プロセス。
//! 画面には「取得した（サーバーで検証するまで未確定）」とだけ出し、「正規」「改ざんなし」とは出さない。
//!
//! # iOS
//!
//! iOS は上の「要求ごとに鍵を作って消す」形を取らない。App Attest の鍵は消す API が無く、1 つの鍵で
//! attestation を 1 回しか取れないため、鍵を 1 つ持ち続ける。keyId の保存先・状態遷移・期限と同時の要求
//! （実行中は次の OS の操作を始めない、渡せなかった attestation の鍵は捨てる）は
//! `docs/architecture/app-attest-ios.md` に従う。宣言は DeviceCheck と entitlement `appattest-environment`。

use std::fmt;
use std::time::Duration;

use crate::error::AppAttestError;

/// 要求を受け付けてから結果を確定するまでの期限（Rust のドライバだけが持つ）。仮の値で、実機確認で見直す。
pub const ATTEST_DEADLINE: Duration = Duration::from_secs(30);
/// ドライバが作る challenge の長さ（バイト）。
pub const CHALLENGE_LEN: usize = 32;
/// challenge の最大バイト数（Android の `setAttestationChallenge` の上限）。
pub const MAX_CHALLENGE_BYTES: usize = 128;
/// 証明書チェーンの最大件数。仮の値。
pub const MAX_CERTS: usize = 10;
/// 証明書チェーン全体の最大バイト数。仮の値。
pub const MAX_TOTAL_BYTES: usize = 64 * 1024;

/// 空のチェーン・0 バイトの証明書・空の assertion のときの `Internal` の識別子（SSOT）。
pub const EMPTY: &str = "app_attest empty";
/// 鍵の生成・取得に失敗した（iOS は keyId の保存が読めない・鍵が捨てられたを含む）ときの `Internal` の識別子（SSOT）。
pub const KEYSTORE: &str = "app_attest keystore";
/// 期限切れのときの `Internal` の識別子（SSOT）。
pub const TIMEOUT: &str = "app_attest timeout";
/// 上限超過のときの `Internal` の識別子（SSOT）。
pub const TOO_LARGE: &str = "app_attest too_large";
/// iOS の `DCError.serverUnavailable` のときの `Internal` の識別子（SSOT）。
pub const SERVER_UNAVAILABLE: &str = "app_attest server_unavailable";
/// 1 プロセスで鍵を作る回数の上限に達したときの `Internal` の識別子（SSOT。iOS だけが返す）。
pub const KEY_LIMIT: &str = "app_attest key_limit";

/// 検査済みの challenge。`Debug` は値を伏せる（契約表 8）。
#[derive(Clone, PartialEq, Eq)]
pub struct Challenge(Vec<u8>);

impl Challenge {
    /// challenge のバイト列。
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for Challenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Challenge(<redacted>, {} bytes)", self.0.len())
    }
}

/// challenge を検査する。空または [`MAX_CHALLENGE_BYTES`] 超過は `InvalidInput`。
pub fn validate_challenge(bytes: &[u8]) -> Result<Challenge, AppAttestError> {
    if bytes.is_empty() || bytes.len() > MAX_CHALLENGE_BYTES {
        return Err(AppAttestError::InvalidInput);
    }
    Ok(Challenge(bytes.to_vec()))
}

/// OS が返した証明データ。中身は解釈しない。`Debug` は件数と合計バイト数だけを出す。
///
/// Android は DER の証明書チェーンで葉から順、iOS は CBOR の attestation object 1 つ。
/// 件数の上限（[`MAX_CERTS`]）は iOS では 1 件なので効かず、合計バイトの上限は両方に効く。
#[derive(Clone, PartialEq, Eq)]
pub struct Attestation {
    /// 証明データの要素（Android は証明書を葉から順、iOS は attestation object 1 つ）。
    pub certs: Vec<Vec<u8>>,
}

impl Attestation {
    /// 証明書の件数。
    pub fn count(&self) -> usize {
        self.certs.len()
    }

    /// 全証明書の合計バイト数。
    pub fn total_bytes(&self) -> usize {
        self.certs.iter().map(Vec::len).sum()
    }
}

impl fmt::Debug for Attestation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Attestation({} certs, {} bytes)",
            self.count(),
            self.total_bytes()
        )
    }
}

/// iOS の assertion object（attest 済みの鍵の署名）。中身は解釈しない。`Debug` はバイト数だけを出す。
#[derive(Clone, PartialEq, Eq)]
pub struct Assertion {
    /// OS が返したバイト列。
    pub bytes: Vec<u8>,
}

impl fmt::Debug for Assertion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Assertion({} bytes)", self.bytes.len())
    }
}

/// 1 回の要求で取れた証明データ。鍵の最初の要求は attestation、attest 済みの鍵は assertion。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proof {
    /// 鍵の attestation（Android は常にこちら）。
    Attestation(Attestation),
    /// attest 済みの鍵の assertion（iOS）。
    Assertion(Assertion),
}

impl Proof {
    /// 証明データの合計バイト数。
    pub fn total_bytes(&self) -> usize {
        match self {
            Proof::Attestation(a) => a.total_bytes(),
            Proof::Assertion(a) => a.bytes.len(),
        }
    }
}

/// 鍵の番号。プロセス内で鍵が替わるたびに進む数で、keyId でも画面の要求の世代でもない。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyNumber(pub u64);

/// [`AppAttest::attest`] の結果。証明データと、それを作った鍵の番号。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attested {
    /// 証明データ。
    pub proof: Proof,
    /// 証明データを作った鍵の番号（[`AppAttest::discard_key`] に渡す）。
    pub key: KeyNumber,
}

/// 証明書チェーンを検査する。空のチェーンや 0 バイトの証明書は `Internal(EMPTY)`、上限超過は
/// `Internal(TOO_LARGE)`。正常値はそのまま返す（中身は解釈しない）。
pub fn check_result(a: Attestation) -> Result<Attestation, AppAttestError> {
    if a.certs.is_empty() || a.certs.iter().any(Vec::is_empty) {
        return Err(AppAttestError::Internal(EMPTY));
    }
    if a.count() > MAX_CERTS || a.total_bytes() > MAX_TOTAL_BYTES {
        return Err(AppAttestError::Internal(TOO_LARGE));
    }
    Ok(a)
}

/// 証明データを検査する。attestation は [`check_result`]、assertion は空なら `Internal(EMPTY)`、
/// [`MAX_TOTAL_BYTES`] 超過なら `Internal(TOO_LARGE)`。
pub fn check_proof(p: Proof) -> Result<Proof, AppAttestError> {
    match p {
        Proof::Attestation(a) => check_result(a).map(Proof::Attestation),
        Proof::Assertion(a) if a.bytes.is_empty() => Err(AppAttestError::Internal(EMPTY)),
        Proof::Assertion(a) if a.bytes.len() > MAX_TOTAL_BYTES => {
            Err(AppAttestError::Internal(TOO_LARGE))
        }
        p => Ok(p),
    }
}

/// 端末・アプリの真正性証明の契約（モジュール doc の「契約」節）。
pub trait AppAttest: Send + Sync {
    /// OS の CSPRNG で `buf` を埋める（challenge 用）。作れなければ失敗にし、固定値で埋めない。
    fn fill_random(&self, buf: &mut [u8]) -> Result<(), AppAttestError>;

    /// `challenge` を結び付けた証明データと、それを作った鍵の番号を返す。
    /// `remaining` は期限までの残り時間。iOS は残りが [`ATTEST_DEADLINE`] の半分未満なら `attestKey` を始めず
    /// `Internal(`[`TIMEOUT`]`)` を返す（鍵は生成済みのまま次の要求へ回す）。
    fn attest(
        &self,
        challenge: &Challenge,
        remaining: Duration,
    ) -> Result<Attested, AppAttestError>;

    /// 今の鍵が `key` のときだけ捨て、次の要求で新しい鍵を作らせる。待たずに戻る。
    /// Android は要求ごとに鍵を消すため何もしない。
    fn discard_key(&self, key: KeyNumber);

    /// 番号によらず今の鍵を捨てる（番号の付いた結果が無いとき用）。待たずに戻る。
    /// Android は何もしない。
    fn discard_current_key(&self);
}

/// Android・iOS 以外の OS のフォールバック。ダミーの成功実装へは倒さない。
pub struct UnsupportedAppAttest;

impl AppAttest for UnsupportedAppAttest {
    fn fill_random(&self, _: &mut [u8]) -> Result<(), AppAttestError> {
        Err(AppAttestError::Unsupported)
    }

    fn attest(&self, _: &Challenge, _: Duration) -> Result<Attested, AppAttestError> {
        Err(AppAttestError::Unsupported)
    }

    fn discard_key(&self, _: KeyNumber) {}

    fn discard_current_key(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn att(certs: &[usize]) -> Attestation {
        Attestation {
            certs: certs.iter().map(|n| vec![0xAB; *n]).collect(),
        }
    }

    #[test]
    fn challenge_boundaries() {
        assert!(validate_challenge(&[]).is_err());
        assert!(validate_challenge(&[1]).is_ok());
        assert!(validate_challenge(&[1; MAX_CHALLENGE_BYTES]).is_ok());
        assert!(matches!(
            validate_challenge(&[1; MAX_CHALLENGE_BYTES + 1]),
            Err(AppAttestError::InvalidInput)
        ));
    }

    #[test]
    fn check_result_rejects_bad_chains() {
        for bad in [att(&[]), att(&[10, 0]), att(&[0])] {
            assert!(matches!(
                check_result(bad),
                Err(AppAttestError::Internal(EMPTY))
            ));
        }
        assert!(matches!(
            check_result(att(&[1; MAX_CERTS + 1])),
            Err(AppAttestError::Internal(TOO_LARGE))
        ));
        assert!(matches!(
            check_result(att(&[MAX_TOTAL_BYTES + 1])),
            Err(AppAttestError::Internal(TOO_LARGE))
        ));
    }

    #[test]
    fn check_result_keeps_valid_chain() {
        let a = check_result(att(&[100, 200])).unwrap();
        assert_eq!((a.count(), a.total_bytes()), (2, 300));
        assert!(check_result(att(&[MAX_TOTAL_BYTES])).is_ok());
    }

    #[test]
    fn debug_never_shows_values() {
        let c = validate_challenge(&[0xDE, 0xAD, 0xBE, 0xEF]).unwrap();
        let s = format!("{c:?}");
        assert!(s.contains("redacted") && s.contains("4 bytes"), "{s}");
        assert!(!s.contains("222") && !s.contains("173") && !s.contains("190"));
        let a = Attestation {
            certs: vec![vec![171, 205, 239]],
        };
        let s = format!("{a:?}");
        assert!(!s.contains("171") && !s.contains("205"), "{s}");
        assert!(s.contains("1 certs") && s.contains("3 bytes"));
        let p = Proof::Assertion(Assertion {
            bytes: vec![171, 205],
        });
        let s = format!("{p:?}");
        assert!(!s.contains("171") && s.contains("2 bytes"), "{s}");
    }

    #[test]
    fn check_proof_rejects_bad_assertions_and_keeps_valid_ones() {
        let asr = |n: usize| Proof::Assertion(Assertion { bytes: vec![1; n] });
        assert!(matches!(
            check_proof(asr(0)),
            Err(AppAttestError::Internal(EMPTY))
        ));
        assert!(matches!(
            check_proof(asr(MAX_TOTAL_BYTES + 1)),
            Err(AppAttestError::Internal(TOO_LARGE))
        ));
        assert_eq!(
            check_proof(asr(MAX_TOTAL_BYTES)).unwrap().total_bytes(),
            MAX_TOTAL_BYTES
        );
        assert!(matches!(
            check_proof(Proof::Attestation(att(&[]))),
            Err(AppAttestError::Internal(EMPTY))
        ));
        assert_eq!(
            check_proof(Proof::Attestation(att(&[3, 4])))
                .unwrap()
                .total_bytes(),
            7
        );
    }

    #[test]
    fn unsupported_is_not_a_fake_success() {
        let c = validate_challenge(&[1; CHALLENGE_LEN]).unwrap();
        assert!(matches!(
            UnsupportedAppAttest.attest(&c, ATTEST_DEADLINE),
            Err(AppAttestError::Unsupported)
        ));
        assert!(matches!(
            UnsupportedAppAttest.fill_random(&mut [0; 4]),
            Err(AppAttestError::Unsupported)
        ));
    }
}
