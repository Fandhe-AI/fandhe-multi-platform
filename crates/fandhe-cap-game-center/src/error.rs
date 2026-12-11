//! game-center の失敗の種類。OS の文言・エラーコードは持たない（ログ・`Debug` に出さない契約）。

/// サインインの失敗。
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GameCenterError {
    /// この OS・端末では使えない。
    #[error("このプラットフォームでは未対応です: game-center")]
    Unsupported,
    /// サインインしていない（サインイン画面を閉じた・期限内に終わらなかったを含む）。
    #[error("サインインしていません: game-center")]
    NotSignedIn,
    /// アプリがゲーム基盤に登録されていない（iOS は App Store Connect のアプリと capability）。
    #[error("アプリがゲーム基盤に登録されていません: game-center")]
    NotConfigured,
    /// 保護者による制限などで、この利用者は使えない。
    #[error("この利用者は制限されています: game-center")]
    Restricted,
    /// 上記以外の失敗（通信・画面を出せない等）。
    #[error("内部エラーが発生しました: game-center")]
    Internal,
}
