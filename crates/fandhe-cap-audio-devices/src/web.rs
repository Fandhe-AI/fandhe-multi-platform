//! audio-devices の Web 経路（`navigator.mediaDevices.enumerateDevices()`。旧 #1333、#1509 で `fandhe-web-dom` から移した）。
//!
//! 画面の状態型には依存しない（`consumer-app-structure.md` §8.1）。2 つの入口が同じ読み取り（`browser::start`）を使う。
//! - 公開入口: `driver::begin_audio_devices` が [`begin_read`] で呼び、結果を `driver::bridge::SLOT` へ置く
//! - 画面 effect: `driver` の wasm32 版 `audio_devices_show_effect`（DOM 出力の画面）が `start` を呼び、結果を画面へ返す
//!
//! 契約（写像・busy・期限を張らないこと）は `contract.rs` の「Web（wasm32）」節が正。範囲は一覧のみで、
//! 出力先の選択（`selectAudioOutput` / `setSinkId`）は扱わない。
//!
//! # 読み取り方
//!
//! - 各要素から `kind` と `label` だけを `Reflect` で読む。`deviceId` / `groupId` は読まない
//!   （フィンガープリントに使える識別子を取らない）
//! - `getUserMedia` は呼ばない。マイクを開かず、許可ダイアログも出さない
//! - 許可前は仕様上 `label` が空になる。`audioinput` / `audiooutput` のどれにも名前が無く要素があるなら
//!   「許可前」とみなし、件数も信用せず [`AudioDirection::AfterMicPermission`] にする
//! - 出力を列挙できるかは `HTMLMediaElement.prototype.setSinkId` の有無で判定する。無ければ出力は `Unavailable`
//! - Permissions Policy（`microphone` / `speaker-selection`）で禁止された方向は、ブラウザが結果から除外するため
//!   `Unavailable`。判定 API（`document.permissionsPolicy`）が無く一覧が空の方向も、禁止と区別できないので `Unavailable`
//! - 例外の `message` は読まない（security.md A09）
//!
//! # 守る範囲 / 守らない範囲
//!
//! 守る: 要求 id の照合（捨てた・古い要求の結果を新しい要求へ結びつけない）、0 件・取得不可・許可前の区別、
//! 失敗を成功値へ畳まないこと、ID を取らないこと、名前の加工と件数上限、Promise の確定まで次の開始を断ること。
//! 守らない: ブラウザ間の表記・粒度の一致、Chrome が並べる「既定」「通信」の擬似エントリ（除外に `deviceId` が要る）、
//! 読み取り後の接続・取り外しの反映（`devicechange` は購読せず再取得まで）、複数タブ間の一致、
//! 非表示タブ等で `enumerateDevices` が確定しない場合の期限、入力 0 台でマイクを許可できない環境の出力が許可前のまま残ること。

use crate::contract::{AudioDeviceList, AudioDirection, listed};
use crate::error::AudioDevicesError;

/// `kind` と `label` の組から一覧を作る純関数。両方向とも `Unavailable` なら `Err(Internal)`（嘘の成功にしない）。
///
/// `*_policy` は Permissions Policy が方向ごとに列挙を許すか（`microphone` / `speaker-selection`）。
/// `Some(false)` は禁止で、ブラウザが該当方向を結果から除外するため `Unavailable` にする。
/// `None`（判定 API が無い）で一覧が空のときも、禁止による除外と区別できないので確定の 0 件にせず `Unavailable` にする。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn list_from_entries(
    entries: &[(String, String)],
    output_supported: bool,
    input_policy: Option<bool>,
    output_policy: Option<bool>,
) -> Result<AudioDeviceList, AudioDevicesError> {
    let labels = |kind: &str| -> Vec<Option<String>> {
        entries
            .iter()
            .filter(|(k, _)| k == kind)
            .map(|(_, l)| Some(l.clone()))
            .collect()
    };
    let inputs = labels("audioinput");
    let outputs = labels("audiooutput");
    let granted = inputs
        .iter()
        .chain(&outputs)
        .flatten()
        .any(|l| !l.trim().is_empty());
    // 禁止、または空で許可を確認できない方向は「0 件」と言えない。
    let unverifiable =
        |policy: Option<bool>, empty: bool| policy == Some(false) || (policy.is_none() && empty);
    let list = AudioDeviceList {
        inputs: if unverifiable(input_policy, inputs.is_empty()) {
            AudioDirection::Unavailable
        } else if !granted && !inputs.is_empty() {
            AudioDirection::AfterMicPermission
        } else {
            listed(inputs)
        },
        outputs: if !output_supported || unverifiable(output_policy, outputs.is_empty()) {
            AudioDirection::Unavailable
        } else if !granted {
            AudioDirection::AfterMicPermission
        } else {
            listed(outputs)
        },
    };
    if list.inputs == AudioDirection::Unavailable && list.outputs == AudioDirection::Unavailable {
        return Err(AudioDevicesError::Internal);
    }
    Ok(list)
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use js_sys::{Array, Function, Promise, Reflect};
    use wasm_bindgen::prelude::*;

    use super::list_from_entries;
    use crate::driver::bridge::{self, Outcome};
    use crate::error::AudioDevicesError;

    fn get(target: &JsValue, name: &str) -> JsValue {
        Reflect::get(target, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
    }

    /// `HTMLMediaElement.prototype.setSinkId` があるか（出力を列挙するブラウザの目印）。
    fn output_supported() -> bool {
        let ctor = get(&js_sys::global(), "HTMLMediaElement");
        let proto = get(&ctor, "prototype");
        get(&proto, "setSinkId").is_function()
    }

    /// `document.permissionsPolicy`（旧 `featurePolicy`）で機能が許可されているか。判定 API が無い・呼べないときは `None`。
    fn policy_allows(feature: &str) -> Option<bool> {
        let doc: JsValue = web_sys::window()?.document()?.into();
        let mut policy = get(&doc, "permissionsPolicy");
        if policy.is_undefined() || policy.is_null() {
            policy = get(&doc, "featurePolicy");
        }
        let f = get(&policy, "allowsFeature");
        if !f.is_function() {
            return None;
        }
        f.unchecked_into::<Function>()
            .call1(&policy, &JsValue::from_str(feature))
            .ok()?
            .as_bool()
    }

    /// `enumerateDevices()` を同期で呼び、Promise の確定後に `on_done` を 1 度だけ呼ぶ（`spawn_local` の中から）。
    /// `window` が無い・secure context でない・`enumerateDevices` が無いときは `Err(Unsupported)`、同期例外・Promise でない
    /// 戻り値は `Err(Internal)` で返し、`on_done` は呼ばない。
    pub(crate) fn start(on_done: impl FnOnce(Outcome) + 'static) -> Result<(), AudioDevicesError> {
        let window = web_sys::window().ok_or(AudioDevicesError::Unsupported)?;
        if !window.is_secure_context() {
            return Err(AudioDevicesError::Unsupported);
        }
        let md = get(&window.navigator().into(), "mediaDevices");
        let f = get(&md, "enumerateDevices");
        if !f.is_function() {
            return Err(AudioDevicesError::Unsupported);
        }
        let promise = f
            .unchecked_into::<Function>()
            .call0(&md)
            .ok()
            .and_then(|p| p.dyn_into::<Promise>().ok())
            .ok_or(AudioDevicesError::Internal)?;
        let output_supported = output_supported();
        let input_policy = policy_allows("microphone");
        let output_policy = policy_allows("speaker-selection");
        wasm_bindgen_futures::spawn_local(async move {
            let result = match wasm_bindgen_futures::JsFuture::from(promise).await {
                Ok(list) => {
                    let entries: Vec<(String, String)> = Array::from(&list)
                        .iter()
                        .map(|d| {
                            (
                                get(&d, "kind").as_string().unwrap_or_default(),
                                get(&d, "label").as_string().unwrap_or_default(),
                            )
                        })
                        .collect();
                    list_from_entries(&entries, output_supported, input_policy, output_policy)
                }
                Err(_) => Err(AudioDevicesError::Internal),
            };
            on_done(result);
        });
        Ok(())
    }

    /// 公開入口の読み取り（`bridge::begin_public` の `start`）。結果は id で照合して slot へ置き
    /// （捨てた・古い id は `deliver` が捨てる）、`#[fandhe::main]` の画面が入力なしでも poll できるよう次フレームを起こす。
    pub(crate) fn begin_read(request_id: u64) -> Result<(), AudioDevicesError> {
        start(move |result| {
            bridge::SLOT.deliver(request_id, result);
            fandhe_runtime::request_repaint();
        })
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) use browser::{begin_read, start};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::MAX_DEVICES;

    fn e(kind: &str, label: &str) -> (String, String) {
        (kind.to_string(), label.to_string())
    }

    fn names(d: &AudioDirection) -> Vec<Option<&str>> {
        match d {
            AudioDirection::Listed(v) => v.iter().map(|d| d.name.as_deref()).collect(),
            other => panic!("Listed ではない: {other:?}"),
        }
    }

    #[test]
    fn granted_lists_both_and_keeps_duplicates() {
        let r = list_from_entries(
            &[
                e("audioinput", " Mic\u{0}1 "),
                e("audioinput", "Mic1"),
                e("audiooutput", "Speaker"),
                e("videoinput", "Cam"),
            ],
            true,
            Some(true),
            Some(true),
        )
        .unwrap();
        assert_eq!(names(&r.inputs), [Some("Mic1"), Some("Mic1")]);
        assert_eq!(names(&r.outputs), [Some("Speaker")]);
    }

    #[test]
    fn before_permission_hides_names_and_counts() {
        let r = list_from_entries(
            &[e("audioinput", ""), e("audiooutput", "")],
            true,
            Some(true),
            Some(true),
        )
        .unwrap();
        assert_eq!(r.inputs, AudioDirection::AfterMicPermission);
        assert_eq!(r.outputs, AudioDirection::AfterMicPermission);
    }

    #[test]
    fn no_inputs_before_permission_is_empty_input_and_pending_output() {
        let r = list_from_entries(&[e("audiooutput", "")], true, Some(true), Some(true)).unwrap();
        assert_eq!(names(&r.inputs), Vec::<Option<&str>>::new());
        assert_eq!(r.outputs, AudioDirection::AfterMicPermission);
    }

    #[test]
    fn output_unsupported_is_unavailable_not_zero() {
        let r =
            list_from_entries(&[e("audioinput", "Mic")], false, Some(true), Some(true)).unwrap();
        assert_eq!(r.outputs, AudioDirection::Unavailable);
        assert_eq!(names(&r.inputs), [Some("Mic")]);
    }

    #[test]
    fn granted_with_no_outputs_is_listed_zero() {
        let r = list_from_entries(&[e("audioinput", "Mic")], true, Some(true), Some(true)).unwrap();
        assert_eq!(names(&r.outputs), Vec::<Option<&str>>::new());
    }

    #[test]
    fn caps_at_max() {
        let many: Vec<_> = (0..70).map(|i| e("audioinput", &format!("d{i}"))).collect();
        let r = list_from_entries(&many, true, Some(true), Some(true)).unwrap();
        assert_eq!(names(&r.inputs).len(), MAX_DEVICES);
    }

    #[test]
    fn policy_denied_direction_is_unavailable_not_zero() {
        let r =
            list_from_entries(&[e("audioinput", "Mic")], true, Some(true), Some(false)).unwrap();
        assert_eq!(r.outputs, AudioDirection::Unavailable);
        let r =
            list_from_entries(&[e("audiooutput", "Spk")], true, Some(false), Some(true)).unwrap();
        assert_eq!(r.inputs, AudioDirection::Unavailable);
    }

    #[test]
    fn both_directions_unavailable_is_failure() {
        assert_eq!(
            list_from_entries(&[], true, Some(false), Some(false)),
            Err(AudioDevicesError::Internal)
        );
        assert_eq!(
            list_from_entries(&[], false, None, None),
            Err(AudioDevicesError::Internal)
        );
        assert!(list_from_entries(&[e("audioinput", "")], true, Some(true), Some(true)).is_ok());
    }

    #[test]
    fn unknown_policy_with_empty_list_is_unavailable() {
        let r = list_from_entries(&[e("audioinput", "Mic")], true, None, None).unwrap();
        assert_eq!(r.outputs, AudioDirection::Unavailable);
        assert_eq!(names(&r.inputs), [Some("Mic")]);
    }
}
