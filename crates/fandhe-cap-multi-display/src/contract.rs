//! 複数ディスプレイ・外部ディスプレイの一覧の契約（Issue #1341、親 #1134）。接続中の画面を
//! 画面ごとの物理解像度・倍率・主画面か・名前で返す橋渡しで、
//! `fandhe-cap-multi-display/src/driver.rs` が間隔つきで [`MultiDisplay::read`] を呼ぶ（pull 型。OS の変化
//! 通知は購読しない）。Web は今は `fandhe-web-dom` 側が同じ [`validate`] を通す（移した後は下の「Web（wasm32）」）。
//!
//! # 契約
//!
//! - **三値**: 読めた（`Ok`）/ 非対応（`MultiDisplayError::Unsupported`）/ 失敗（`MultiDisplayError::Internal`）。
//!   Web の「許可なし」は今は画面側（core）の型で表す。移した後は公開入口のために Web 専用の
//!   `MultiDisplayError::PermissionDenied` を足す（下の「Web（wasm32）」）
//! - サイズは物理ピクセル。Web だけは CSS px × 画面ごとの devicePixelRatio を丸めた「約」の値
//! - `scale` は論理 1 に対する物理の比（取れない・不正は `None`）。`is_primary` は macOS が
//!   `NSScreen.screens` の先頭、Windows が `MONITORINFOF_PRIMARY`。主画面を決められなければ全て false
//! - `name` は OS が返す表示名をそのまま（空文字だけ `None`、trim しない）。取れない OS は `None`
//! - [`validate`] が契約を 1 か所で強制する。空の一覧・サイズ 0 の画面を成功にしない
//! - 個体識別子（EDID シリアル・`CGDisplaySerialNumber`・`Display.getUniqueId()`・
//!   `DisplayAddress`・`DisplayConfig` のパス）を読まない。名前・値をログへ出さない
//! - ミラーリングは OS の返すとおりにする。返るのは「OS が有効と認める論理ディスプレイ」で、
//!   物理ディスプレイの数と一致するとは限らない
//! - 呼び出し: UI スレッドから同期で呼ばれるため短時間で戻ること。最後の一覧を、切断後も
//!   返し続けてはならない
//!
//! # 守る範囲と守らない範囲
//!
//! 守る: 嘘の値を出さないこと、主画面を決められなければ全て false、個体識別子を取らないこと、
//! 1 プロセス内の取得。
//! 守らない: OS 間の粒度の一致（Android の仮想ディスプレイ、Windows の名前なし、Web の「約」）、
//! 反映遅れ（最大 [`READ_INTERVAL`]。Web は背景タブの間引きでさらに遅れる）、ミラーリングの
//! OS 差、複数タブ・複数プロセス、Windows の擬似モニター、画面の位置・並び。
//!
//! # Web（wasm32）
//!
//! Web の実装を `fandhe-web-dom` から本 crate の `web.rs` へ移した後（#1512）の契約。移すまで wasm32 は `Unsupported`。
//! `window.getScreenDetails()` は Promise を返し、許可を求めることがあるため、同期の `platform_multi_display()` は wasm32 でも
//! [`UnsupportedMultiDisplay`]。
//!
//! - 入口: 新しい `begin_multi_display()` が要求 id を返し、`poll_multi_display(id)` が
//!   `Option<Result<Vec<ScreenInfo>, MultiDisplayError>>` を 1 度だけ返す。使わない要求は `discard_multi_display(id)` で捨てる。
//!   要求 1 件で一覧を 1 回読む（画面のような [`READ_INTERVAL`] ごとの読み直しはしない。続けて読むなら begin を繰り返す）。
//!   wasm32 以外の 3 関数は `Unsupported` / `None` / `false`（同期の [`MultiDisplay`] を使う）
//! - 失敗の種類に Web 専用の `MultiDisplayError::PermissionDenied` を足す（上の「三値」の Web の「許可なし」を公開入口でも
//!   失敗に畳まず返すため。ネイティブは返さない）
//! - begin は `getScreenDetails()` を同期で呼んでから戻る（許可を求めるときは transient activation が要るため、前に `await` を挟まない）。
//!   secure context でない・関数が無い → `Err(Unsupported)`、同期例外・Promise でない戻り値 → `Err(Internal)`。結果は届かない
//! - 結果: 解決値の `screens` の各画面から `width`・`height`（CSS px）・`devicePixelRatio`・`isPrimary`・`label` だけを読み、
//!   CSS px × `devicePixelRatio` を丸めた約の物理ピクセルにして [`validate`] に通す（倍率が不明ならサイズ 0 で一覧全体が `Err(Internal)`）。
//!   解決値が object でない・`screens` が配列でない → `Err(Internal)`。reject の `NotAllowedError` → `Err(PermissionDenied)`
//!   （空の一覧にしない）、`SecurityError`（Permissions Policy 等）→ `Err(Unsupported)`、それ以外 → `Err(Internal)`
//! - 公開入口は自分だけの `RequestSlot` を持ち、画面（DOM 出力の `multi_display_show`）と slot を共有しない。読み取りだけで
//!   資源を持たず、`getScreenDetails()` を重ねて呼んでも互いの結果を壊さないため（画面のマウント同士と同じ扱い）。
//!   公開入口の要求が途中の間の begin は `Err(Internal)`
//! - discard は記録を捨てる（Promise は取り消せない）。確定まで次の begin は busy で、確定した結果は id で照合して捨てる
//! - 位置（`left` / `top`）・個体識別子は読まない。名前（`label`）は結果の `ScreenInfo.name` として返すが、ログへ出さず、結果の外に
//!   保持しない（上の「契約」と同じ）。例外の `message` は保持・出力しない

use std::time::Duration;

use crate::error::MultiDisplayError;

/// 画面側が OS を読み直す間隔。本 crate の `driver` と `fandhe-web-dom` が共有する唯一の値。
pub const READ_INTERVAL: Duration = Duration::from_secs(1);

/// 画面 1 枚の情報。
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenInfo {
    /// 幅（物理ピクセル。Web は約）。
    pub width_px: u32,
    /// 高さ（物理ピクセル。Web は約）。
    pub height_px: u32,
    /// 倍率（`None` は不明）。
    pub scale: Option<f32>,
    /// 主画面か。
    pub is_primary: bool,
    /// 表示名（取れない OS は `None`）。
    pub name: Option<String>,
}

/// 接続中の画面を 1 回読む。
pub trait MultiDisplay: Send + Sync {
    /// 現在の画面一覧を返す。呼び出し側が [`validate`] を通す。
    fn read(&self) -> Result<Vec<ScreenInfo>, MultiDisplayError>;
}

/// 常に非対応を返す実装（対応 OS 以外・未実装 OS の dispatch 先）。
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsupportedMultiDisplay;

impl MultiDisplay for UnsupportedMultiDisplay {
    fn read(&self) -> Result<Vec<ScreenInfo>, MultiDisplayError> {
        Err(MultiDisplayError::Unsupported)
    }
}

/// 契約を強制する。空の一覧・サイズ 0 の画面が 1 つでもあれば `Internal`（一部だけ捨てて
/// 個数を偽らない）。不正な `scale` は `None`、主画面がちょうど 1 つでなければ全て false、
/// 空の名前は `None`。並び順は変えない。
pub fn validate(
    r: Result<Vec<ScreenInfo>, MultiDisplayError>,
) -> Result<Vec<ScreenInfo>, MultiDisplayError> {
    let mut screens = r?;
    if screens.is_empty() || screens.iter().any(|s| s.width_px == 0 || s.height_px == 0) {
        return Err(MultiDisplayError::Internal);
    }
    if screens.iter().filter(|s| s.is_primary).count() != 1 {
        screens.iter_mut().for_each(|s| s.is_primary = false);
    }
    for s in &mut screens {
        s.scale = s.scale.filter(|v| v.is_finite() && *v > 0.0);
        if s.name.as_deref() == Some("") {
            s.name = None;
        }
    }
    Ok(screens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scr(primary: bool) -> ScreenInfo {
        ScreenInfo {
            width_px: 100,
            height_px: 50,
            scale: Some(2.0),
            is_primary: primary,
            name: Some("A".into()),
        }
    }

    #[test]
    fn unsupported_never_succeeds() {
        let r = UnsupportedMultiDisplay.read();
        assert!(matches!(r, Err(MultiDisplayError::Unsupported)));
    }

    #[test]
    fn empty_and_zero_size_are_errors() {
        assert!(matches!(
            validate(Ok(vec![])),
            Err(MultiDisplayError::Internal)
        ));
        for (w, h) in [(0, 5), (5, 0)] {
            let mut bad = scr(false);
            bad.width_px = w;
            bad.height_px = h;
            assert!(validate(Ok(vec![scr(true), bad])).is_err());
        }
    }

    #[test]
    fn errors_pass_through() {
        assert!(matches!(
            validate(Err(MultiDisplayError::Unsupported)),
            Err(MultiDisplayError::Unsupported)
        ));
    }

    #[test]
    fn primary_must_be_exactly_one() {
        for v in [vec![scr(false), scr(false)], vec![scr(true), scr(true)]] {
            let out = validate(Ok(v)).unwrap();
            assert!(out.iter().all(|s| !s.is_primary));
        }
        let out = validate(Ok(vec![scr(false), scr(true)])).unwrap();
        assert_eq!(
            out.iter().map(|s| s.is_primary).collect::<Vec<_>>(),
            [false, true]
        );
    }

    #[test]
    fn bad_scale_becomes_none() {
        for v in [f32::NAN, f32::INFINITY, 0.0, -1.0] {
            let mut s = scr(true);
            s.scale = Some(v);
            assert_eq!(validate(Ok(vec![s])).unwrap()[0].scale, None);
        }
    }

    #[test]
    fn name_only_empty_is_none_and_not_trimmed() {
        let mut a = scr(true);
        a.name = Some(String::new());
        let mut b = scr(false);
        b.name = Some(" X ".into());
        let out = validate(Ok(vec![a, b])).unwrap();
        assert_eq!(out[0].name, None);
        assert_eq!(out[1].name.as_deref(), Some(" X "));
    }
}
