//! Android 向け MIDI 入力実装（Issue #1400、親 #1137）。本 crate の `driver.rs::platform_midi` の
//! Android 経路から呼ばれ、`MidiManager` が見せる出力ポートの受信バイト列を
//! `crate::contract::MidiParser` でノートへ組み立てて sink へ流す。Java 側は `MidiHelper`。
//!
//! # 方式: push 型 + 世代（epoch）照合
//!
//! Rust が epoch（プロセス内で単調増加。リセットでも 0 へ戻さない）を採番して
//! `MidiHelper.start(activity, epoch)` へ渡し、Java は開始確定・入力数・受信バイト列を epoch 付きの
//! native コールバックで返す。Rust は「epoch が現在値と一致し sink がある」ときだけ sink を呼ぶ。
//! 停止後・Activity 再生成後に遅れて届いた通知は epoch 不一致で捨てる。
//!
//! # 結果コード（SSOT は Java 側 `MidiHelper.START_*`）
//!
//! `MidiHelper.start` の戻り値: 0 = 受け付けた（確定は非同期の `Started`）/ 1 = 非対応（`FEATURE_MIDI` なし）
//! / 2 = 失敗。未知の値は失敗。0 台の成功は `Started{sources: 0}` で、非対応・失敗とは別。
//!
//! # 並行性の集約（契約表 2・11）
//!
//! ロックは Java の制御ロック 1 本（`MidiHelper.lock`）と、本ファイルの `ROUTER` 1 本だけ。
//! sink はどちらのロックも持たずに呼ぶ（sink の中から `start` / `stop` を呼べる）。件数の通知は Java が
//! ロックの中で HandlerThread へ積むため、届く順は確定した順になる。取得順は「Java → Rust」の一方向で、
//! Rust の `start` / `stop` は `ROUTER` を手放してから JNI を呼ぶ。
//!
//! 守る範囲: 1 プロセス内の順序、非対応・失敗を成功へ畳まないこと、停止・再生成後の通知の破棄、
//! 開いたポートの解放。守らない範囲: `onPause` 後の背景受信の停止制御、BLE MIDI の接続
//! （`openBluetoothDevice` は範囲外）、抜き差し確定との時間差による入力数表示の一時的な食い違い、
//! 開始確定の直前に届いたノート、停止と行き違いの通知（受け手が捨てる）。
//! 演奏内容・デバイス名・例外メッセージはログへ出さない。
//!
//! no-op スタブは置かない: Java の native は Rust の `MidiHelper.start` を経た後でしか呼ばれず、
//! この crate を選ばないアプリではその経路に到達しない（pedometer / mic-record と同じ）。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::contract::{MidiEvent, MidiInput, MidiParser, MidiSink};
use crate::error::MidiError;

/// `MidiHelper.start` の結果コード（SSOT は Java 側 `MidiHelper.START_*`）。
const START_OK: i32 = 0;
const START_UNSUPPORTED: i32 = 1;

/// JNI の受信バイト列の上限。`convert_byte_array` が Vec を確保する前に検査し、超えたら
/// 丸めず捨てる（メモリ枯渇防止。MIDI 1.0 の USB パケットより十分大きい）。
const MAX_DATA_LEN: usize = 4096;

/// Java の開始コードを契約のエラーへ写像する。未知の値は失敗。
fn decode_start(code: i32) -> Result<(), MidiError> {
    match code {
        START_OK => Ok(()),
        START_UNSUPPORTED => Err(MidiError::Unsupported),
        _ => Err(MidiError::Internal),
    }
}

struct State {
    epoch: u64,
    sink: Option<MidiSink>,
    parsers: BTreeMap<i64, MidiParser>,
}

/// epoch・sink・入力ソースごとの running status を 1 本のロックで守る純ロジック（host でテストする）。
/// sink の呼び出しと、外した sink の破棄はロックの外で行う。
struct Router(Mutex<State>);

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
impl Router {
    const fn new() -> Self {
        Self(Mutex::new(State {
            epoch: 0,
            sink: None,
            parsers: BTreeMap::new(),
        }))
    }

    /// ロックの poison は無視して進める（以後の停止が効かなくなるのを避ける）。
    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// 新しい購読を始める。epoch を進めて旧通知を無効にし、新しい epoch を返す。
    fn begin(&self, sink: MidiSink) -> u64 {
        let (epoch, _removed) = self.with(|s| {
            s.epoch += 1;
            s.parsers.clear();
            (s.epoch, s.sink.replace(sink))
        });
        epoch
    }

    /// 購読を外す。以後の通知は epoch 不一致で捨てる。
    fn end(&self) {
        let _removed = self.with(|s| {
            s.epoch += 1;
            s.parsers.clear();
            s.sink.take()
        });
    }

    /// その epoch の sink だけを外す（開始の失敗・受け手なし）。
    fn fail(&self, epoch: u64) {
        let _removed = self.with(|s| {
            if epoch != s.epoch {
                return None;
            }
            s.parsers.clear();
            s.sink.take()
        });
    }

    /// `make` が作った通知を現在の epoch の sink へ渡す。false を返されたら受け手なしとして外す。
    fn emit(&self, epoch: u64, make: impl FnOnce(&mut State) -> Option<MidiEvent>) {
        let target = self.with(|s| {
            let sink = s.sink.clone().filter(|_| epoch == s.epoch)?;
            Some((sink, make(s)?))
        });
        if let Some((sink, ev)) = target
            && !sink(ev)
        {
            self.fail(epoch);
        }
    }

    /// 負値は `usize` へ変換する前に弾く（弾いたら通知しない）。
    fn counts(sources: i32, failed: i32) -> Option<(usize, usize)> {
        Some((
            usize::try_from(sources).ok()?,
            usize::try_from(failed).ok()?,
        ))
    }

    fn started(&self, epoch: u64, sources: i32, failed: i32) {
        self.emit(epoch, |_| {
            let (sources, failed) = Self::counts(sources, failed)?;
            Some(MidiEvent::Started { sources, failed })
        });
    }

    fn sources(&self, epoch: u64, sources: i32, failed: i32) {
        self.emit(epoch, |_| {
            let (sources, failed) = Self::counts(sources, failed)?;
            Some(MidiEvent::Sources { sources, failed })
        });
    }

    /// 入力ソース `key` の running status と未完成メッセージを捨てる（flush・ポート抜去）。
    fn flush(&self, epoch: u64, key: i64) {
        self.with(|s| {
            if epoch == s.epoch {
                s.parsers.remove(&key);
            }
        });
    }

    /// 入力ソース `key` のバイト列を組み立て、完成したノートをまとめて 1 回で流す。
    fn data(&self, epoch: u64, key: i64, bytes: &[u8]) {
        if bytes.len() > MAX_DATA_LEN {
            return;
        }
        self.emit(epoch, |s| {
            let parser = s.parsers.entry(key).or_default();
            let notes: Vec<_> = bytes.iter().filter_map(|b| parser.feed(*b)).collect();
            (!notes.is_empty()).then_some(MidiEvent::Notes(notes))
        });
    }
}

#[cfg(target_os = "android")]
static ROUTER: Router = Router::new();

#[cfg(target_os = "android")]
struct AndroidMidi;

#[cfg(target_os = "android")]
impl MidiInput for AndroidMidi {
    fn start(&self, sink: MidiSink) -> Result<(), MidiError> {
        let epoch = ROUTER.begin(sink);
        // ROUTER を手放してから JNI を呼ぶ（Java → Rust の一方向を守る）。
        let result = match call_activity(Some(epoch)) {
            Some(code) => decode_start(code),
            None => Err(MidiError::Internal),
        };
        if result.is_err() {
            ROUTER.fail(epoch);
        }
        result
    }

    fn stop(&self) {
        ROUTER.end();
        // Java の onDestroy が先に片付けている場合の失敗は無視してよい。
        let _ = call_activity(None);
    }
}

/// `MidiHelper.start(Activity, long)`（`Some(epoch)`、戻り値は結果コード）または
/// `MidiHelper.stop(Activity)`（`None`）を JNI で呼ぶ。`None` の戻りは呼び出し失敗。
/// `unsafe` は共通層 `fandhe_platform_android::with_activity_class` に閉じている。
#[cfg(target_os = "android")]
fn call_activity(epoch: Option<u64>) -> Option<i32> {
    use fandhe_platform_android::{JniCallFailed, with_activity_class};
    let app = fandhe_platform_android::android_app()?;
    with_activity_class(
        &app,
        jni::jni_str!("com.fandhe.platform.MidiHelper"),
        |env, activity, class| -> Result<i32, JniCallFailed> {
            let r = (|| match epoch {
                Some(e) => Ok(env
                    .call_static_method(
                        class,
                        jni::jni_str!("start"),
                        jni::jni_sig!((android.app.Activity, long) -> int),
                        &[
                            jni::objects::JValue::Object(activity),
                            jni::objects::JValue::Long(e as jni::sys::jlong),
                        ],
                    )?
                    .i()?),
                None => {
                    env.call_static_method(
                        class,
                        jni::jni_str!("stop"),
                        jni::jni_sig!((android.app.Activity) -> ()),
                        &[jni::objects::JValue::Object(activity)],
                    )?;
                    Ok::<i32, jni::errors::Error>(0)
                }
            })();
            if r.is_err() && env.exception_check() {
                // 例外は自動クリアされない（jni 0.22）。後続 JNI に影響させない。
                env.exception_clear();
            }
            Ok(r?)
        },
    )
    .ok()
}

/// `MidiHelper.nativeOnMidiStarted`（Java 側）から呼ばれる JNI エクスポート。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`#[unsafe(no_mangle)]` は JNI 命名規約上の固定
/// シンボル名で、本クレートは cdylib として 1 つの Android 実行単位にのみリンクされるため
/// 他シンボルと衝突しない（既存の JNI エクスポートと同じ根拠）。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_MidiHelper_nativeOnMidiStarted<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    epoch: jni::sys::jlong,
    sources: jni::sys::jint,
    failed: jni::sys::jint,
) {
    ROUTER.started(epoch as u64, sources, failed);
}

/// `MidiHelper.nativeOnMidiSources`（Java 側）から呼ばれる JNI エクスポート（抜き差し）。
/// 固定シンボル名の根拠は `nativeOnMidiStarted` と同じ。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_MidiHelper_nativeOnMidiSources<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    epoch: jni::sys::jlong,
    sources: jni::sys::jint,
    failed: jni::sys::jint,
) {
    ROUTER.sources(epoch as u64, sources, failed);
}

/// `MidiHelper.nativeOnMidiData`（Java 側）から呼ばれる JNI エクスポート。受信バイト列は
/// ログへ出さない。長さは `convert_byte_array` の前に検査する。
/// 固定シンボル名の根拠は `nativeOnMidiStarted` と同じ。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_MidiHelper_nativeOnMidiData<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    epoch: jni::sys::jlong,
    key: jni::sys::jlong,
    bytes: jni::objects::JByteArray<'caller>,
) {
    let outcome = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        if bytes.is_null() {
            return Ok(());
        }
        let len = bytes.len(env)?;
        if len > MAX_DATA_LEN {
            return Ok(());
        }
        let owned = env.convert_byte_array(&bytes)?;
        ROUTER.data(epoch as u64, key, &owned);
        Ok(())
    });
    // JVM 境界を越えて panic させない（`with_env` が `catch_unwind` 済み）。
    let _ = outcome.into_outcome();
}

/// `MidiHelper.nativeOnMidiFlush`（Java 側）から呼ばれる JNI エクスポート。`onFlush` と
/// ポート抜去で、その入力ソースのパーサーを捨てる。固定シンボル名の根拠は `nativeOnMidiStarted` と同じ。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_MidiHelper_nativeOnMidiFlush<'caller>(
    _env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    epoch: jni::sys::jlong,
    key: jni::sys::jlong,
) {
    ROUTER.flush(epoch as u64, key);
}

/// Android の `MidiInput` 実装を返す（`fandhe-cap-midi/src/driver.rs` の dispatch から呼ばれる）。
#[cfg(target_os = "android")]
pub(crate) fn implementation() -> Arc<dyn MidiInput> {
    Arc::new(AndroidMidi)
}

/// `lib.rs` の `cfg(any(target_os = "android", test))` でホストのテストビルドにも載るための形。
/// dispatch は Android でしか呼ばない。非対応を返し、成功へは倒さない。
#[cfg(not(target_os = "android"))]
#[allow(dead_code)]
pub(crate) fn implementation() -> Arc<dyn MidiInput> {
    Arc::new(crate::contract::UnsupportedMidiInput)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::NoteEvent;
    use std::sync::atomic::{AtomicUsize, Ordering};

    type Log = Arc<Mutex<Vec<String>>>;

    fn sink(log: &Log, ret: bool) -> MidiSink {
        let log = log.clone();
        Arc::new(move |ev| {
            let s = match ev {
                MidiEvent::Started { sources, failed } => format!("started {sources} {failed}"),
                MidiEvent::Sources { sources, failed } => format!("sources {sources} {failed}"),
                MidiEvent::Notes(n) => format!(
                    "notes {}",
                    n.iter()
                        .map(|e: &NoteEvent| format!("{}:{}", e.on as u8, e.note))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                MidiEvent::Failed(_) => "failed".into(),
            };
            log.lock().unwrap().push(s);
            ret
        })
    }

    fn setup(ret: bool) -> (Router, u64, Log) {
        let log = Log::default();
        let r = Router::new();
        let e = r.begin(sink(&log, ret));
        (r, e, log)
    }

    fn lines(log: &Log) -> Vec<String> {
        log.lock().unwrap().clone()
    }

    #[test]
    fn stale_epoch_is_dropped() {
        let (r, e, log) = setup(true);
        r.started(e - 1, 1, 0);
        r.sources(e + 1, 1, 0);
        r.data(e - 1, 0, &[0x90, 60, 100]);
        assert!(lines(&log).is_empty());
        r.started(e, 2, 1);
        assert_eq!(lines(&log), ["started 2 1"]);
    }

    #[test]
    fn nothing_after_end_or_before_begin() {
        let r = Router::new();
        r.data(0, 0, &[0x90, 60, 100]);
        let (r2, e, log) = setup(true);
        r2.end();
        r2.data(e, 0, &[0x90, 60, 100]);
        r2.started(e, 0, 0);
        assert!(lines(&log).is_empty());
    }

    #[test]
    fn parsers_are_per_source() {
        let (r, e, log) = setup(true);
        r.data(e, 1, &[0x90, 60, 100]);
        r.data(e, 2, &[0x80, 61, 0]);
        // running status は key ごと: key 1 は note on のまま。
        r.data(e, 1, &[62, 100]);
        assert_eq!(lines(&log), ["notes 1:60", "notes 0:61", "notes 1:62"]);
    }

    #[test]
    fn flush_resets_only_that_source() {
        let (r, e, log) = setup(true);
        r.data(e, 1, &[0x90, 60, 100]);
        r.data(e, 2, &[0x90, 61, 100]);
        // key 1 は未完成メッセージの途中で flush。running status も消えるため後続は無視される。
        r.data(e, 1, &[0x90, 62]);
        r.flush(e - 1, 1);
        r.flush(e, 1);
        r.data(e, 1, &[100, 63, 100]);
        r.data(e, 2, &[62, 100]);
        assert_eq!(lines(&log), ["notes 1:60", "notes 1:61", "notes 1:62"]);
    }

    #[test]
    fn non_note_messages_are_ignored() {
        let (r, e, log) = setup(true);
        r.data(e, 1, &[0xB0, 7, 100, 0xF0, 1, 2, 0xF7, 0x90, 200]);
        assert!(lines(&log).is_empty());
    }

    #[test]
    fn sink_false_detaches() {
        let (r, e, log) = setup(false);
        r.data(e, 1, &[0x90, 60, 100]);
        r.data(e, 1, &[0x90, 61, 100]);
        assert_eq!(lines(&log).len(), 1);
    }

    /// sink を呼ぶ間も、外した sink を破棄する間もロックを持たない（中から `start` / `stop` を呼んでも止まらない）。
    #[test]
    fn sink_is_called_and_dropped_outside_the_lock() {
        struct Probe(Arc<Router>, Arc<AtomicUsize>);
        impl Probe {
            fn check(&self) {
                assert!(self.0.0.try_lock().is_ok(), "ロックを持ったまま");
                self.1.fetch_add(1, Ordering::SeqCst);
            }
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                self.check();
            }
        }
        let (r, n) = (Arc::new(Router::new()), Arc::new(AtomicUsize::new(0)));
        let sink = |ret: bool| -> MidiSink {
            let p = Probe(r.clone(), n.clone());
            Arc::new(move |_| {
                p.check();
                ret
            })
        };
        let e = r.begin(sink(true));
        r.started(e, 0, 0);
        r.sources(e, 1, 0);
        r.data(e, 1, &[0x90, 60, 100]);
        assert_eq!(n.load(Ordering::SeqCst), 3);
        let e = r.begin(sink(true));
        r.fail(e);
        r.begin(sink(true));
        r.end();
        assert_eq!(n.load(Ordering::SeqCst), 6);
        let e = r.begin(sink(false));
        r.started(e, 0, 0);
        assert_eq!(n.load(Ordering::SeqCst), 8);
    }

    /// 通知の中で始め直した購読は、古い sink が false を返しても外れない。
    #[test]
    fn restart_inside_sink_survives_old_sink_returning_false() {
        let (r, log) = (Arc::new(Router::new()), Log::default());
        let (r2, next) = (r.clone(), sink(&log, true));
        let e = r.begin(Arc::new(move |_| {
            r2.begin(next.clone());
            false
        }));
        r.started(e, 0, 0);
        r.started(e + 1, 2, 0);
        assert_eq!(lines(&log), ["started 2 0"]);
    }

    #[test]
    fn fail_only_detaches_same_epoch() {
        let (r, e, log) = setup(true);
        r.fail(e - 1);
        r.started(e, 0, 0);
        assert_eq!(lines(&log).len(), 1);
        r.fail(e);
        r.started(e, 0, 0);
        assert_eq!(lines(&log).len(), 1);
    }

    #[test]
    fn decode_start_maps_codes() {
        assert!(decode_start(0).is_ok());
        assert!(matches!(decode_start(1), Err(MidiError::Unsupported)));
        assert!(matches!(decode_start(2), Err(MidiError::Internal)));
        assert!(matches!(decode_start(99), Err(MidiError::Internal)));
        assert!(matches!(decode_start(-1), Err(MidiError::Internal)));
    }

    #[test]
    fn oversize_and_negative_counts_are_dropped() {
        let (r, e, log) = setup(true);
        r.data(e, 1, &vec![0u8; MAX_DATA_LEN + 1]);
        r.started(e, -1, 0);
        r.sources(e, 0, -1);
        assert!(lines(&log).is_empty());
    }
}
