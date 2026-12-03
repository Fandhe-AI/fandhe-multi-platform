//! Phase 11 の拡充ループ（親 #1013）型サンプル「ドラッグ & ドロップ」（Issue #1014）の
//! effect ドライバ。`fandhe_core::screens::drag_drop`（端末依存ゼロ）へ、egui が
//! 観測したホバー/ドロップのイベントを橋渡しする（`fandhe-gallery` の `screens/registry.rs` の
//! `effect` 区画から `fn(&S, &CompletionSender<S>)` として呼ばれる契約、`fandhe_runtime::EffectFn`
//! 参照）。
//!
//! ドロップ領域はウィンドウ全体
//! （egui の `ViewportBuilder::drag_and_drop` は `None` のまま winit の既定＝有効に
//! 任せている。入口（`fandhe` の `src/entry/`）の変更は不要）。領域外へ出た = ウィンドウ外 =
//! `HoveredFileCancelled` として扱われる。
//!
//! # デスクトップ（macOS/Windows）と iOS/Android で経路が分かれる理由
//!
//! iOS/Android では egui-winit がドラッグ & ドロップイベントを一切発火させないため
//! （`HostView::file_drag` は常に空を返す）、[`drive`]（本
//! モジュールの経路）をそのまま流用できない。[`drag_drop_effect`] は
//! `target_os` に応じて [`drive`]（デスクトップ）と [`drive_events`] +
//! [`crate::drop_session`]（iOS は `crate::ios` 経由で `UIDropInteraction`
//! を橋渡し、Issue #1015。Android は `fandhe_runtime::request_repaint` 呼び出し込みの
//! JNI 受け口が直接 `drop_session` を駆動、Issue #1016）の経路に分かれる。デスクトップの
//! [`drive`] を iOS/Android で呼んではいけない（`file_drag()` が常に「ホバー無し」を
//! 返すため、ホバー中の間、毎フレーム誤って `cancel_hover` が送られてしまう）。Windows の
//! OLE ドロップ登録は winit の既定に任せている（本モジュールは何も登録しない）。
//! Web（wasm32）の DOM 出力の画面は同名の wasm32 版 `drag_drop_effect`（`fandhe_platform_web::Applier` を受け取る。
//! #1521 で `fandhe-web-dom` から移した）が動かし、本ファイルのネイティブ版（読み取りに `std::thread::spawn` を使う）は
//! wasm32 では外す（crate doc の「Web（wasm32）」）。
//!
//! # egui-winit 0.33.3 の挙動（設計の前提）
//!
//! - `HoveredFile` はホバー一覧へ追加される
//! - `HoveredFileCancelled` はホバー一覧を空にする
//! - `DroppedFile` はホバー一覧を空にしてドロップ一覧へ 1 回だけ積む。
//!   `RawInput::take` がドロップ一覧を移動するため、2 フレーム目以降には現れない
//!
//! # ライフサイクル・並行性（契約表 1・2、Issue #1014 自己点検）
//!
//! デスクトップには Activity 再生成に相当する再生成が無い。ホバー中にウィンドウを
//! 閉じれば画面状態ごと破棄され、「最後に届いた値」を返し続ける経路も無い
//! （ドロップ一覧は 1 フレーム限りの push 型イベント）。
//!
//! 実ファイルの読み取り（最大 [`MAX_DROP_FILES`] 件 ×
//! `fandhe_device::drag_drop::MAX_FILE_BYTES`、合計最大 256 MiB）はワーカー
//! スレッドへ逃がす（低速ディスク・ネットワーク越しのファイルで UI スレッドが
//! 応答しなくなるのを防ぐ、codex 指摘 #1018 対応）。これにより「要求 → 完了」の
//! 往復が生じるため、`fandhe_core::screens::drag_drop::DragDropState::generation`
//! による最小限の世代照合（[`drive`] 参照）が必要になった。二重送信自体は
//! （生成した世代を確認する前段の）[`drive`] の分岐順（ドロップ優先 →
//! ホバー開始 → ホバー取り消し）と `state.hovering` の比較で防ぐ。
//!
//! 読み取りはドロップごとに専用スレッドで行い、同時に生きる読み取りスレッドを
//! [`MAX_READERS`] 本までに抑える（[`ReaderSlot`]）。codex 指摘 #1018 は
//! 「ドロップのたびにスレッドが無制限に増える」と「単一ワーカーだと応答しない
//! ファイル（低速なネットワークドライブ等）の読み取り中に新しいドロップが進まない」の
//! 両方を挙げたため、上限付きで並べる形にした。上限に達している間のドロップは
//! 待たせずに即座に失敗として返す（固まった表示にしない、契約表 2・6）。
//! 追い越された仕事は [`LATEST_GENERATION`] との照合で次のファイル 1 件
//! 読み終えた時点で切り上がり、完了通知も世代照合で捨てられる。
//!
//! ドロップ開始時は [`begin_drop_read`] が前回の結果表示（`items`/`status`/
//! `error`）を即座にクリアする。クリアしないと、読み取りに時間がかかる
//! ドロップの最中、完了まで前回の「受け取りました」という表示が残り続けて
//! 新しい操作の結果と誤認される（レビュー指摘 2 対応）。

use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use fandhe_core::screens::drag_drop::{
    DragDropState, DropItem, FAILED_PREFIX, begin_drop_read, begin_hover, cancel_hover,
    finish_drop_with_overflow, is_current_generation, next_generation,
};
use fandhe_device::drag_drop::{DropError, MAX_DROP_FILES, read_dropped, read_dropped_from};

use fandhe_runtime::CompletionSender;

// `drop_session` はターゲット非依存（`lib.rs` の `pub mod drop_session` に cfg が無い）なので、`DropEvent` は
// iOS に限らず常に import する。[`drive_events`] 自体もホストの `cargo test` から
// 常に呼べるようにするため（`drive` と同じ「ロジックはホストの `cargo test` で
// 検証する」方針、`fandhe-cap-gamepad` の `android.rs` と同型）。
use crate::drop_session::{DropEvent, DroppedItem};

/// 直近に読み取りスレッドへ渡した世代番号（codex 指摘 #1018 対応）。
///
/// 読み取りスレッド（[`drive`] が立てる）は 1 ファイル読むたびにこの static と
/// 突き合わせ、既に新しいドロップへ差し替えられていれば残りを読まずに抜ける。
/// これにより、処理中に別のドロップで追い越された仕事は「次のファイルの
/// 読み取り 1 回分」で切り上がる（低速な共有ドライブ越しの連続ドロップで
/// 同一ジョブの I/O が積み上がるのを防ぐ）。
///
/// デスクトップ限定（[`drive`] 経路専用）。iOS では読み取りを起動側
/// （本 crate の `ios.rs::fandhe_rust_drag_drop_item`）が同期に 1 件ずつ処理し、
/// 世代照合は [`crate::drop_session::DropSessions`] のセッション id が兼ねるため
/// 参照されない（`cfg_attr` は iOS ビルドでの `dead_code` 誤検知を避けるため）。
#[cfg_attr(
    any(target_os = "ios", target_os = "android", target_arch = "wasm32"),
    allow(dead_code)
)]
static LATEST_GENERATION: AtomicU64 = AtomicU64::new(0);

/// 同時に生きる読み取りスレッドの上限。応答しないファイルの読み取りが残っていても
/// 新しいドロップを進められる本数を確保しつつ、スレッドが無制限に増えないようにする
/// （モジュール doc 参照）。デスクトップ限定（上記 [`LATEST_GENERATION`] と同じ理由）。
// ponytail: 固定の本数上限。応答しない読み取りが上限まで溜まると、それらが返るまで
// 新しいドロップは失敗になる。I/O を中断できる非同期 API へ移すときに見直す。
#[cfg_attr(
    any(target_os = "ios", target_os = "android", target_arch = "wasm32"),
    allow(dead_code)
)]
const MAX_READERS: usize = 4;

/// 生きている読み取りスレッドの数。デスクトップ限定（上記と同じ理由）。
#[cfg_attr(
    any(target_os = "ios", target_os = "android", target_arch = "wasm32"),
    allow(dead_code)
)]
static ACTIVE_READERS: AtomicUsize = AtomicUsize::new(0);

/// 読み取りスレッド 1 本ぶんの枠。[`ReaderSlot::acquire`] で確保し、drop で返す
/// （スレッドが panic で終わっても枠を返すため RAII にしている）。デスクトップ限定
/// （上記と同じ理由）。
#[cfg_attr(
    any(target_os = "ios", target_os = "android", target_arch = "wasm32"),
    allow(dead_code)
)]
struct ReaderSlot;

impl ReaderSlot {
    /// 上限未満なら枠を 1 つ確保する。上限に達していれば `None`。
    // 後継の `try_update` は最低版（`rust-version`）の Rust に無い。
    #[allow(deprecated)]
    fn acquire() -> Option<Self> {
        ACTIVE_READERS
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < MAX_READERS).then_some(n + 1)
            })
            .ok()
            .map(|_| ReaderSlot)
    }
}

impl Drop for ReaderSlot {
    fn drop(&mut self) {
        ACTIVE_READERS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// 読み取りスレッドが上限に達しているときのドロップ結果（1 件の失敗行）。デスクトップ
/// 限定（上記 [`LATEST_GENERATION`] と同じ理由）。
#[cfg_attr(
    any(target_os = "ios", target_os = "android", target_arch = "wasm32"),
    allow(dead_code)
)]
const BUSY_REASON: &str = "前の読み込みが終わっていないため受け取れません";

/// Web の DOM 出力の画面で、非対応・リスナーの登録に失敗したときの案内（`error` へ `FAILED_PREFIX` 付きで出す）。
#[cfg(target_arch = "wasm32")]
const UNAVAILABLE: &str = "このブラウザではドラッグ & ドロップを使えません";

/// iOS で `UIDropInteraction` の取り付けに失敗したときに一度だけ出す案内（接頭辞込み）。
#[cfg(target_os = "ios")]
const INSTALL_FAILED_MESSAGE: &str = "失敗しました: ドロップの受け取りを準備できませんでした";

/// `registry.rs` の `effect` 区画から `drag_drop` 画面用に配線される effect ドライバ。
/// iOS/Android/デスクトップで経路が分かれる（モジュール doc「デスクトップと iOS/Android
/// で経路が分かれる理由」参照）。
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(unused_variables))]
pub fn drag_drop_effect(state: &DragDropState, sender: &CompletionSender<DragDropState>) {
    register_teardown();
    #[cfg(target_os = "ios")]
    {
        // 毎フレーム、install 成否に関わらず先に呼ぶ（画面が表示中である証跡を
        // 更新する。`ios_drag_drop::mark_active` doc・codex 指摘 #1019 参照）。
        crate::ios::mark_active();
        match crate::ios::ensure_installed() {
            Some(crate::ios::InstallResult::Installed) => {
                let _ = sender.send(Box::new(|s: &mut DragDropState| {
                    if s.error == INSTALL_FAILED_MESSAGE {
                        s.error.clear();
                    }
                }));
            }
            Some(crate::ios::InstallResult::Failed) => {
                // 同じ文言を毎フレーム連打しない（契約表 4）。成功したら同じ文言のときだけ消す。
                let _ = sender.send(Box::new(|s: &mut DragDropState| {
                    if s.error != INSTALL_FAILED_MESSAGE {
                        s.error = INSTALL_FAILED_MESSAGE.to_string();
                    }
                }));
            }
            None => {}
        }
        drive_events(sender, crate::drop_session::take_events());
    }
    #[cfg(target_os = "android")]
    {
        // Android は取り付け（`setOnDragListener`）を Java 側 `DragDropHelper` が担うため、
        // iOS の `ensure_installed`/`mark_active` に相当する処理は無い（Issue #1016
        // 実装計画 §3-1）。JNI 受け口（`android.rs` の `nativeOnDragDrop*`）が
        // 毎フレームではなくイベント発生時に `crate::drop_session` へ push し、そのたびに
        // `fandhe_runtime::request_repaint()` を呼ぶため、ここでは溜まったイベントを
        // drain するだけでよい（契約表 4）。
        drive_events(sender, crate::drop_session::take_events());
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let (hovering, dropped) = sender.host_view().file_drag();
        drive(state, sender, hovering, dropped);
    }
}

/// [`DropEvent`] を状態機械（`fandhe_core::screens::drag_drop`）へ適用する、GUI にも
/// ObjC にも依存しない純粋な分岐部分（iOS 経路）。[`drive`]（デスクトップ経路）と
/// 同様、ホストの `cargo test` で検証できるようにするため、`sender`/`events` を
/// 引数で受け取る形にしている。
///
/// 判定はすべてこの関数の呼び出し時点（`events` を受け取った時点）の最新の `state`
/// に対して行う（契約表 2「並行性・世代」）。`events` は
/// [`crate::drop_session::take_events`] が返す順序どおりに 1 件ずつ適用する。iOS/Android
/// 共通（`drag_drop_effect` の両分岐から呼ばれる）。
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
fn drive_events(sender: &CompletionSender<DragDropState>, events: Vec<DropEvent>) {
    for event in events {
        match event {
            DropEvent::Hover(true) => {
                let _ = sender.send(Box::new(|s: &mut DragDropState| {
                    begin_hover(s);
                }));
            }
            // 既に hovering でなければ何もしない（`cancel_hover` 自体が no-op、
            // `reading` 中は status を上書きしない: `fandhe_core::screens::
            // drag_drop::cancel_hover` の既存契約に委譲する）。
            DropEvent::Hover(false) => {
                let _ = sender.send(Box::new(|s: &mut DragDropState| {
                    cancel_hover(s);
                }));
            }
            DropEvent::Began(session) => {
                let _ = sender.send(Box::new(move |s: &mut DragDropState| {
                    begin_drop_read(s, session);
                }));
            }
            DropEvent::Finished {
                session,
                items,
                overflow,
            } => {
                let mut items: Vec<DropItem> = items.into_iter().map(into_drop_item).collect();
                // `finish_drop_with_overflow` は「超過分が 1 件の集約行として
                // 既に `items` に含まれている」契約（`read_all`/コア側 doc 参照）。
                // `drop_session::DropSessions::item` は個々の読み込み結果しか
                // 積まないため、ここで集約行を追加してから渡す。
                if let Some(item) = overflow_item(overflow) {
                    items.push(item);
                }
                let _ = sender.send(Box::new(move |s: &mut DragDropState| {
                    // 古い世代（差し替えられたセッション）の完了通知を捨てる
                    // （契約表 2、`drive` の `is_current_generation` 照合と同じ判断）。
                    if !is_current_generation(s, session) {
                        return;
                    }
                    finish_drop_with_overflow(s, items, overflow);
                }));
            }
        }
    }
}

/// 契約側の [`DroppedItem`] を画面用の [`DropItem`] へ変換する（画面の型を知ってよいのは本ファイルだけ）。
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
fn into_drop_item(item: DroppedItem) -> DropItem {
    DropItem {
        name: item.name,
        result: item.result,
    }
}

/// GUI（`egui::Context`）に依存しない純粋な分岐部分。`hovering`/`dropped` を
/// 引数で受け取ることで、`fandhe-cap-tilt-motion` の `driver.rs::drive` や dynamic-type の `drive` と
/// 同様プラットフォーム cfg 抜きでテストできるようにしている。
///
/// 評価順序が重要: ドロップされたフレームでは egui-winit が既にホバー一覧を
/// 空にしているため、1 の分岐（ドロップ）を最初に評価しないと 3 の分岐
/// （キャンセル）に化けてしまう。送ったフレームの次のフレームでは、先頭で
/// 完了が適用されてから本関数が呼ばれる（`fandhe-render-egui` の `app.rs` が `drain_completions` してから描画する順序）ため、
/// `state.hovering` は既に更新済みで二重送信は起きない。
///
/// ドロップ時は世代を即座に（同期の完了で）確定させてからワーカースレッドを
/// 起動する。次のフレームで別のドロップが来ても、その時点で `state.generation`
/// は既に確定済みなので新しい世代と衝突しない。ワーカーの読み取り完了時は
/// `state.generation` と照合し、後続のドロップに上書きされていれば
/// （契約表 2「古い世代の完了通知を照合して捨てているか」）結果を捨てる。
///
/// デスクトップ限定（上記 [`LATEST_GENERATION`] と同じ理由。iOS は [`drive_events`]）。
#[cfg_attr(
    any(target_os = "ios", target_os = "android", target_arch = "wasm32"),
    allow(dead_code)
)]
fn drive(
    state: &DragDropState,
    sender: &CompletionSender<DragDropState>,
    hovering: bool,
    dropped: Vec<Option<PathBuf>>,
) {
    if !dropped.is_empty() {
        // 枠を先に確保する。上限に達していれば世代を進めず（読み込み中のドロップを
        // 無効にしない、Cursor Bugbot 指摘 PR #1018）、表示中の結果にも触れずに
        // 失敗の文言だけを出す。読み込み中の分は完了すれば通常どおり反映される。
        let Some(slot) = ReaderSlot::acquire() else {
            let _ = sender.send(Box::new(|s: &mut DragDropState| {
                cancel_hover(s);
                s.error = format!("{FAILED_PREFIX}{BUSY_REASON}");
            }));
            return;
        };

        let generation = next_generation(state);
        // 新しいドロップを最新世代として即座に公開する。処理中のジョブは次に
        // 1 ファイル読み終えた時点でこれを見て自分が古いと気づき切り上げる。
        LATEST_GENERATION.store(generation, Ordering::SeqCst);
        let _ = sender.send(Box::new(move |s: &mut DragDropState| {
            begin_drop_read(s, generation);
        }));

        // ドロップごとに読み取りスレッドを立てる（同時に生きる本数は
        // [`MAX_READERS`] まで、モジュール doc 参照）。
        let sender = sender.clone();
        std::thread::spawn(move || {
            let (items, overflow) = read_all(dropped, generation);
            // 読み終えた時点で枠を返してから結果を送る（受け取った側が
            // 次のドロップを出したとき、この枠が埋まったままにならないように）。
            // panic で抜けた場合も `slot` の drop で枠は返る。
            drop(slot);
            let _ = sender.send(Box::new(move |s: &mut DragDropState| {
                if !is_current_generation(s, generation) {
                    return;
                }
                finish_drop_with_overflow(s, items, overflow);
            }));
        });
    } else if hovering && !state.hovering {
        let _ = sender.send(Box::new(|s: &mut DragDropState| {
            begin_hover(s);
        }));
    } else if !hovering && state.hovering {
        let _ = sender.send(Box::new(|s: &mut DragDropState| {
            cancel_hover(s);
        }));
    }
}

/// ドロップされたパスの一覧を [`DropItem`] へ変換する。[`MAX_DROP_FILES`] を
/// 超えた分は読まない上に [`DropItem`] へも変換せず、件数を 1 件へ集約して
/// `TooMany` にする（`fandhe_device::drag_drop` モジュール doc 「1 回のドロップで
/// 読む件数の上限」参照）。超過分を 1 件ずつ処理・保持すると、大量ドロップ時に
/// 入力件数に比例してメモリ確保・描画コストが増え続け上限の意味が無くなるため、
/// 入力件数そのものをここで打ち切る（codex 指摘 #1018 対応）。
///
/// 戻り値の第 2 要素は実際の超過件数（`(名前, 理由)` を 1 件へ畳んだ表示行とは
/// 別に保持する）。`finish_drop_with_overflow` へそのまま渡し、集約行 1 件では
/// 総件数・失敗件数の表示が実数より少なくなるのを防ぐ（codex 指摘 #1018 対応）。
///
/// 呼び出し元 [`drive`] がワーカースレッド上で呼ぶ（最大 [`MAX_DROP_FILES`] ×
/// `fandhe_device::drag_drop::MAX_FILE_BYTES` の同期読み取りを UI スレッドから
/// 追い出すため、codex 指摘 #1018 対応）。
///
/// `generation` は自分がこの読み取りを始めた時点の世代。1 ファイル読むたびに
/// [`LATEST_GENERATION`] と突き合わせ、既に新しいドロップに差し替えられていれば
/// 残りを読まずに打ち切る（完了通知は [`drive`] 側の [`is_current_generation`]
/// でどのみち捨てられるため UI には影響しない。ワーカー自体の寿命を縮めるための
/// キャンセルであり、codex 指摘 #1018「連続ドロップで読み取りワーカーが無制限に
/// 増える」対応）。
///
/// 名前・内容・パスをログへ出さない（security.md A09）。
///
/// デスクトップ限定（上記 [`LATEST_GENERATION`] と同じ理由）。
#[cfg_attr(
    any(target_os = "ios", target_os = "android", target_arch = "wasm32"),
    allow(dead_code)
)]
fn read_all(paths: Vec<Option<PathBuf>>, generation: u64) -> (Vec<DropItem>, usize) {
    let overflow = paths.len().saturating_sub(MAX_DROP_FILES);
    let mut items = Vec::new();
    for path in paths.into_iter().take(MAX_DROP_FILES) {
        if LATEST_GENERATION.load(Ordering::SeqCst) != generation {
            break;
        }
        items.push(match path {
            None => DropItem {
                name: display_name(None),
                result: Err(DropError::Unreadable.to_string()),
            },
            Some(path) => match read_dropped(&path) {
                Ok(picked) => DropItem {
                    name: picked.name,
                    result: Ok(picked.bytes.len()),
                },
                Err(e) => DropItem {
                    name: display_name(Some(&path)),
                    result: Err(e.to_string()),
                },
            },
        });
    }
    if let Some(item) = overflow_item(overflow) {
        items.push(item);
    }
    (items, overflow)
}

/// 上限（[`MAX_DROP_FILES`]）超過分を 1 件へ集約した表示行。`overflow == 0` なら
/// `None`。デスクトップ（[`read_all`]）と iOS（本 crate の `ios.rs::
/// fandhe_rust_drag_drop_begin` が超過分を計算し、読み込み完了後に集約する側）の
/// 両方で使う共通部品（安易な複製を避ける、実装計画 §2.2「再利用」）。
pub(crate) fn overflow_item(overflow: usize) -> Option<DropItem> {
    (overflow > 0).then(|| DropItem {
        name: format!("（他 {overflow} 件）"),
        result: Err(DropError::TooMany.to_string()),
    })
}

/// 失敗行に出す表示用の名前。パスから取れなければ「（名前なし）」にする
/// （フルパスは表示・ログに出さない、security.md A09）。デスクトップ限定
/// （上記 [`LATEST_GENERATION`] と同じ理由。iOS は `.m` 側の `suggestedName`/
/// ファイル名を使う）。
#[cfg_attr(
    any(target_os = "ios", target_os = "android", target_arch = "wasm32"),
    allow(dead_code)
)]
fn display_name(path: Option<&std::path::Path>) -> String {
    path.and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "（名前なし）".to_string())
}

/// Android の JNI 受け口（本 crate の `android.rs` の `nativeOnDragDropItem`）が fd から得た
/// 結果を [`DroppedItem`] へ変換する、FFI を含まない純粋な分岐部分（ホストの `cargo test`
/// で検証できるようにする切り出し、本 crate の `ios.rs::build_item` と同じ方針）。
///
/// `code` の意味（`MainActivity.java` の `nativeOnDragDropItem` 宣言コメントと対）:
/// - `0`: 通常ファイル（`file` に fd から開いたハンドルが入る契約）
/// - `1`: フォルダだった（`ContentResolver#getType` が `Document.MIME_TYPE_DIR`）
/// - `2`: 読めなかった（URI 無し・上限到達による埋め・`openFileDescriptor` 失敗等、
///   Java 側 `deliverDropItem` 参照）
/// - それ以外、または `code == 0` なのに `file` が `None`（契約違反）: 未知の値を
///   成功へ丸めず読めない扱いにする（契約表 6「嘘の成功」）
///
/// 読み取り（[`read_dropped_from`]）は本関数の中で行う。呼び出し元
/// （本 crate の `android.rs` の `nativeOnDragDropItem`）がロックの外（`crate::drop_session::item`
/// 呼び出し前）で本関数を呼ぶ契約（`drop_session.rs` モジュール doc「判定と更新は同じ
/// ロックの内側」参照。ロック保持中に I/O を行わない）。
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn item_from_fd(code: i32, file: Option<File>, name: String) -> DroppedItem {
    match (code, file) {
        (0, Some(file)) => match read_dropped_from(file, name.clone()) {
            Ok(picked) => DroppedItem {
                name: picked.name,
                result: Ok(picked.bytes.len()),
            },
            Err(e) => DroppedItem {
                name,
                result: Err(e.to_string()),
            },
        },
        (1, _) => DroppedItem {
            name,
            result: Err(DropError::Folder.to_string()),
        },
        _ => DroppedItem {
            name,
            result: Err(DropError::Unreadable.to_string()),
        },
    }
}

/// 終了処理と Android の再生成時の破棄を登録表（`fandhe_runtime::teardown`）へ登録する（Issue #1453）。
/// 公開の入口・effect・公開型のメソッドの先頭で呼ぶ。初めて使われたときに登録され、2 回目以降は何もしない。
pub(crate) fn register_teardown() {
    #[cfg(target_os = "android")]
    fandhe_runtime::teardown::register(
        fandhe_runtime::teardown::Teardown::new("drag-drop")
            .on_android_recreate(crate::reset_sessions),
    );
}

/// DOM 出力の画面（wasm32 版 `drag_drop_effect`）のマウント単位の状態。解放（[`release_mount`]）をホストの `cargo test`
/// で確かめるため、wasm32 の外にも置く。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Default)]
struct Entry {
    /// ドラッグ中のファイルが文書上にあるか（`dragover` の高頻度発火を `begin_hover` へ間引くためだけに使う）。
    hovering: bool,
    /// 直近のドロップで払い出した世代番号。`drop` のハンドラだけが書き換えるため、`DragDropState::generation` と常に一致する。
    generation: u64,
    /// 直近に `dragenter`/`dragover` を受け取った時刻（単調時計 `performance.now()`、ms）。監視が「`dragover` が一定時間来ない」＝
    /// セッション終了（取り消し含む）を検知するために使う。
    last_dragover_ms: f64,
    /// `setInterval` の登録に失敗し、`requestAnimationFrame` の監視へ切り替える必要があるか。
    raf_watchdog_fallback: bool,
    /// `requestAnimationFrame` の監視ループが回っているか（ホバー中だけ回す。二重起動の防止と再始動の判定、codex 指摘 PR #1020）。
    raf_watchdog_running: bool,
    /// 解放（[`release_mount`]）で行う後始末（`document` のリスナーの取り外し・監視の `clearInterval`）。closure も中で捨てる。
    undo: Vec<Box<dyn FnOnce()>>,
}

thread_local! {
    /// マウント ID ごとの登録状態。行の有無は「このマウントが初期化済みか」の判定にも使う（wasm32 版 `drag_drop_effect`）。
    static ENTRIES: std::cell::RefCell<std::collections::HashMap<u64, Entry>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// マウント破棄時の解放（wasm32 版 `drag_drop_effect` が `on_mount_release` に登録する、#1635）。行を消してから後始末を
/// すべて行う。`requestAnimationFrame` の監視は次の tick で行が無い（ホバー中でない）のを見て自分で止まり、読み取り中の
/// `spawn_local` は世代の照合（行が無ければ不一致）で残りを読まずに抜ける（書き込みは `Applier` が捨てる）。2 回目以降は何もしない。
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
fn release_mount(mount_id: u64) {
    let removed = ENTRIES.with(|m| m.borrow_mut().remove(&mount_id));
    for undo in removed.into_iter().flat_map(|e| e.undo) {
        undo();
    }
}

/// DOM 出力の画面の `p`（案内・状態・失敗と、受け取った一覧の行）に出す文（#844）。
#[cfg(any(target_arch = "wasm32", test))]
fn paragraphs(s: &fandhe_core::screens::drag_drop::DragDropState) -> Vec<String> {
    use fandhe_core::Node;
    use fandhe_core::screens::drag_drop::{current_screen, error_text, hint_text, status_text};
    let mut v = vec![hint_text(s), status_text(s), error_text(s)];
    // 一覧の行だけが `Node::Text`（案内・状態・失敗は `DynamicText`・`StyledText`）。
    current_screen(s).visit_expanded(s, |n| {
        if let Node::Text(t) = n {
            v.push(t.clone());
        }
    });
    v
}

/// DOM 出力（`fandhe-web-dom` の `mount_with_effect`）の画面が使う wasm32 版の effect（#1521 で `fandhe-web-dom` の
/// `drag_drop.rs` から移した）。公開入口（`web.rs` の `poll`）の購読とは別に、マウントごとに
/// `document` のリスナーを持つ。読み取り（候補の確定・`arrayBuffer()`・上限）は `web.rs` を共用する。
///
/// - ドロップ領域は文書全体。`mount.rs` は再描画のたびに root 配下を全部作り直すため、子要素にはリスナーを置けない。
///   `document` に置くと、領域外への drop でブラウザがファイルを開いてページを離れる既定動作も一緒に止まる
/// - ホバー中は `dragover` の高頻度発火を [`begin_hover`] へ送らない（`Entry::hovering` で間引く）
/// - 取り消し: `relatedTarget` が無く座標がビューポートの外の `dragleave`（全再構築で要素が消えると飛ぶ疑似の leave は
///   内側の座標で来る。PR #1020 レビュー指摘）、`Escape` の `keydown`（OS 起点のドラッグには `dragend` が届かない）、
///   `dragover` が途切れたときの監視（`setInterval`。登録できなければホバー中だけ `requestAnimationFrame`）
/// - 世代: `drop` の同期ハンドラだけが `Entry::generation` を書き換え、`DragDropState::generation` と一致させる。
///   読み取りは `spawn_local` で 1 件ずつ、追い越されたら残りを読まない。完了は [`is_current_generation`] で照合する
/// - 登録失敗: 4 本のリスナーのどれかが付かなければ付けた分を外し、[`FAILED_PREFIX`] 付きの案内にする。`ENTRIES` の行は
///   終端状態として残す（消すと次の再描画で登録し直して同じ失敗を繰り返す、契約表 4・9）
/// - マウントの破棄: `on_mount_release` に登録した [`release_mount`] でリスナーと監視を外す（#1635）
///
/// 守らない: `relatedTarget` と座標を正しく送らない古い WebKit のちらつき、`dragover` の間隔が監視の猶予より長い環境での
/// 誤った取り消し（次の `dragover` で戻る）、複数タブ（ほかは crate doc の「Web（wasm32）」）。
#[cfg(target_arch = "wasm32")]
mod web_screen {
    use std::cell::RefCell;
    use std::rc::Rc;

    use fandhe_core::screens::drag_drop::{
        DragDropState, FAILED_PREFIX, begin_drop_read, begin_hover, cancel_hover,
        finish_drop_with_overflow, is_current_generation,
    };
    use fandhe_platform_web::{Applier, on_mount_release};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use web_sys::{DragEvent, Event, KeyboardEvent, MouseEvent};

    use super::{
        ENTRIES, Entry, UNAVAILABLE, into_drop_item, overflow_item, paragraphs, release_mount,
    };
    use crate::MAX_DROP_FILES;
    use crate::web::{collect_candidates, has_file_item, is_outside_viewport, read_candidate};

    type EventClosure = Closure<dyn FnMut(Event)>;
    /// [`schedule_raf_watchdog`] の自己再スケジュールクロージャを保持するスロット。
    type RafWatchdogSlot = Rc<RefCell<Option<Closure<dyn FnMut()>>>>;

    /// `dragover` が来なくなってから、ドラッグセッション終了（取り消し含む）と
    /// みなすまでの猶予（[`handle_watchdog`] 参照）。
    const DRAGOVER_STALE_MS: f64 = 700.0;
    /// 監視タイマーの実行間隔（[`handle_watchdog`] 参照）。
    const DRAGOVER_WATCHDOG_MS: i32 = 300;

    /// 経過時間の起点に使う単調時計（`performance.now()`、ms）。`Date.now()` は壁時計で、時刻合わせで
    /// 戻ると差が負になり、[`handle_watchdog`] がホバーの終わりを検知できなくなる（#1589）。
    fn now_ms() -> f64 {
        web_sys::window()
            .and_then(|w| w.performance())
            .map_or(0.0, |p| p.now())
    }

    /// `mount_id` の世代が `generation` と一致するか（追い越し検知、モジュール doc 参照）。
    fn is_latest(mount_id: u64, generation: u64) -> bool {
        ENTRIES.with(|cell| {
            cell.borrow()
                .get(&mount_id)
                .map(|e| e.generation == generation)
                .unwrap_or(false)
        })
    }

    /// `mount_id` で現在ドラッグがホバー中か（[`Entry::hovering`]、モジュール
    /// doc 参照）。[`handle_drop`] の完了クロージャが、先行ドロップの読み取り中に
    /// 割り込んだ別のドラッグのホバー状態を上書きしないための読み取り専用問い合わせ
    /// （codex 指摘、PR #1020）。
    fn is_hovering(mount_id: u64) -> bool {
        ENTRIES.with(|cell| {
            cell.borrow()
                .get(&mount_id)
                .map(|e| e.hovering)
                .unwrap_or(false)
        })
    }

    /// `document` に文書全体をドロップ領域とするリスナー 4 本（`dragenter`/`dragover`
    /// は共有クロージャ）を 1 度だけ登録する。登録に失敗したら登録済みの分を外して
    /// `Closure` を捨て、失敗を表示する（契約表 9・6、モジュール doc 参照）。
    fn register(mount_id: u64, applier: Applier<DragDropState>) {
        ENTRIES.with(|cell| {
            cell.borrow_mut().insert(mount_id, Entry::default());
        });

        let Some(window) = web_sys::window() else {
            applier.apply(|s| s.error = format!("{FAILED_PREFIX}{UNAVAILABLE}"));
            return;
        };
        let Some(document) = window.document() else {
            applier.apply(|s| s.error = format!("{FAILED_PREFIX}{UNAVAILABLE}"));
            return;
        };

        let on_hover: EventClosure = {
            let applier = applier.clone();
            Closure::new(move |event: Event| handle_hover(mount_id, event, &applier))
        };
        let on_leave: EventClosure = {
            let applier = applier.clone();
            Closure::new(move |event: Event| handle_leave(mount_id, event, &applier))
        };
        // Esc によるドラッグ取り消しを拾うための 4 本目のリスナー
        // （モジュール doc「Esc によるドラッグ取り消し」節参照）。
        let on_keydown: EventClosure = {
            let applier = applier.clone();
            Closure::new(move |event: Event| handle_keydown(mount_id, event, &applier))
        };
        let on_drop: EventClosure = {
            let applier = applier.clone();
            Closure::new(move |event: Event| handle_drop(mount_id, event, &applier))
        };

        let registered = document
            .add_event_listener_with_callback("dragenter", on_hover.as_ref().unchecked_ref())
            .and_then(|()| {
                document
                    .add_event_listener_with_callback("dragover", on_hover.as_ref().unchecked_ref())
            })
            .and_then(|()| {
                document.add_event_listener_with_callback(
                    "dragleave",
                    on_leave.as_ref().unchecked_ref(),
                )
            })
            .and_then(|()| {
                document.add_event_listener_with_callback(
                    "keydown",
                    on_keydown.as_ref().unchecked_ref(),
                )
            })
            .and_then(|()| {
                document.add_event_listener_with_callback("drop", on_drop.as_ref().unchecked_ref())
            })
            .is_ok();

        if !registered {
            let _ = document.remove_event_listener_with_callback(
                "dragenter",
                on_hover.as_ref().unchecked_ref(),
            );
            let _ = document
                .remove_event_listener_with_callback("dragover", on_hover.as_ref().unchecked_ref());
            let _ = document.remove_event_listener_with_callback(
                "dragleave",
                on_leave.as_ref().unchecked_ref(),
            );
            let _ = document.remove_event_listener_with_callback(
                "keydown",
                on_keydown.as_ref().unchecked_ref(),
            );
            let _ = document
                .remove_event_listener_with_callback("drop", on_drop.as_ref().unchecked_ref());
            // ENTRIES からは外さない（終端状態として保持する）。
            // ここで remove すると `drag_drop_effect` の
            // `already_initialized` 判定が次回の再描画で false に戻り、
            // `register` が呼び直されて同じ失敗を無限に繰り返す。
            applier.apply(|s| s.error = format!("{FAILED_PREFIX}{UNAVAILABLE}"));
            return;
        }

        // 解放（`release_mount`）で外す。closure は外した後にここで捨てる。
        let listeners: Box<dyn FnOnce()> = {
            let document = document.clone();
            Box::new(move || {
                for (name, f) in [
                    ("dragenter", &on_hover),
                    ("dragover", &on_hover),
                    ("dragleave", &on_leave),
                    ("keydown", &on_keydown),
                    ("drop", &on_drop),
                ] {
                    let _ = document
                        .remove_event_listener_with_callback(name, f.as_ref().unchecked_ref());
                }
            })
        };
        push_undo(mount_id, listeners);

        // OS 起点のドラッグ取り消しを検知する監視タイマー（[`handle_watchdog`]
        // 参照）。4 本のリスナーとは異なり、登録に失敗しても本来のドラッグ &
        // ドロップ機能（受け取り・キャンセル自体）は成立するため、失敗時は
        // `FAILED_PREFIX` エラーへは倒さない（契約表 6 は「嘘の成功」を禁じる
        // ものであり、本体機能が実際に動く状態で補助機能の欠落をエラー扱いに
        // する必要はない）。ただし監視を諦めるだけだと、OS 側が起点の外部
        // ドラッグで keydown も届かない環境では hovering が取り消し後も残り
        // 続ける唯一の検知経路が失われる（codex 指摘、PR #1020）。
        // `requestAnimationFrame` は `setInterval` とは別の API（CSP 等の
        // 失敗要因を必ずしも共有しない）のため、代替の終了検知として使う。
        let on_watchdog: Closure<dyn FnMut()> = {
            let applier = applier.clone();
            Closure::new(move || handle_watchdog(mount_id, &applier))
        };
        if let Ok(handle) = window.set_interval_with_callback_and_timeout_and_arguments_0(
            on_watchdog.as_ref().unchecked_ref(),
            DRAGOVER_WATCHDOG_MS,
        ) {
            push_undo(
                mount_id,
                Box::new(move || {
                    window.clear_interval_with_handle(handle);
                    drop(on_watchdog);
                }),
            );
        } else {
            // ここでは開始しない。ホバー中しか意味の無い監視のため、
            // フラグだけ立てて実際の起動は [`handle_hover`] がホバー開始時に行う
            // （[`schedule_raf_watchdog`] 参照、codex 指摘 PR #1020）。
            ENTRIES.with(|cell| {
                if let Some(entry) = cell.borrow_mut().get_mut(&mount_id) {
                    entry.raf_watchdog_fallback = true;
                }
            });
        }
    }

    /// 解放で行う後始末を `mount_id` の行へ積む。
    fn push_undo(mount_id: u64, undo: Box<dyn FnOnce()>) {
        ENTRIES.with(|cell| {
            if let Some(entry) = cell.borrow_mut().get_mut(&mount_id) {
                entry.undo.push(undo);
            }
        });
    }

    /// [`register`] の `setInterval` 登録が失敗した場合の代替監視ループ。
    /// [`handle_watchdog`] と同じ判定を `requestAnimationFrame` の自己再スケジュール
    /// で回す（登録失敗を代替の終了検知なしに黙って諦めない、codex 指摘 PR #1020）。
    ///
    /// ホバー中（[`Entry::hovering`]）だけ回す。ドラッグが一度も始まらない、
    /// または終了した後まで毎フレーム回り続けると無駄な `handle_watchdog` 呼び出しが
    /// 続くため（codex 指摘、PR #1020）、[`handle_hover`] がホバー開始のたびに
    /// この関数を呼んで起動し、tick 自身がホバー終了を検知したら自己再スケジュール
    /// をやめて [`Entry::raf_watchdog_running`] を下ろす。次にホバーが始まれば
    /// [`handle_hover`] が再びこの関数を呼んで起動し直す。[`Entry::raf_watchdog_running`]
    /// で二重起動を防ぐ。
    ///
    /// 自己再スケジュールのクロージャは `Rc<RefCell>` で自身を捕捉する定番の
    /// wasm-bindgen 手筋。`Entry` へは保持させず、この自己参照サイクルだけで
    /// 生存させる（解放の [`release_mount`] が行を消すと、次の tick でホバー中でないと
    /// みなして止まる）。`window`/`requestAnimationFrame`
    /// 自体が取れない場合はループを開始しない（多重で失敗を諦めるだけであり、
    /// 本体機能には影響しない）。ループ終了時（tick 内で自己再スケジュールを
    /// やめる分岐）に `slot` へ `None` を代入してこの循環を切る。切らないと
    /// `slot`（`Closure` と捕捉した `applier`）の参照カウントが 0 にならず、
    /// ドラッグを繰り返すたびに蓄積する（codex 指摘、PR #1020）。
    fn schedule_raf_watchdog(mount_id: u64, applier: Applier<DragDropState>) {
        let already_running = ENTRIES.with(|cell| {
            let mut map = cell.borrow_mut();
            let Some(entry) = map.get_mut(&mount_id) else {
                return true;
            };
            std::mem::replace(&mut entry.raf_watchdog_running, true)
        });
        if already_running {
            return;
        }

        let slot: RafWatchdogSlot = Rc::new(RefCell::new(None));
        let slot_for_tick = slot.clone();
        *slot.borrow_mut() = Some(Closure::new(move || {
            handle_watchdog(mount_id, &applier);
            if is_hovering(mount_id)
                && let Some(window) = web_sys::window()
                && let Some(tick) = slot_for_tick.borrow().as_ref()
                && window
                    .request_animation_frame(tick.as_ref().unchecked_ref())
                    .is_ok()
            {
                return;
            }
            // ホバーが終わった、または `requestAnimationFrame` の再登録に
            // 失敗した場合はここでループを止める。次のホバー開始時に
            // `handle_hover` が改めて起動し直す。
            ENTRIES.with(|cell| {
                if let Some(entry) = cell.borrow_mut().get_mut(&mount_id) {
                    entry.raf_watchdog_running = false;
                }
            });
            // `slot` は自分自身（この `Closure`）を `slot_for_tick` 経由で
            // 捕捉する自己参照サイクルのため、ここで `None` を代入して切らないと
            // Rc の参照カウントが 0 にならず `Closure`（と捕捉した `applier`）が
            // 解放されない（codex 指摘、PR #1020）。ループ終了はここでしか
            // 判定しないため、切る場所もここに限定できる。呼び出し中の
            // `Closure` 自身をここで drop しても、この tick の呼び出しは
            // 既に開始済みで JS 側はこの後この `Closure` を参照しないため安全
            // （wasm-bindgen の自己再スケジュール定番手筋の後始末）。
            *slot_for_tick.borrow_mut() = None;
        }));
        let started = web_sys::window().is_some_and(|window| {
            slot.borrow().as_ref().is_some_and(|tick| {
                window
                    .request_animation_frame(tick.as_ref().unchecked_ref())
                    .is_ok()
            })
        });
        if !started {
            // 初回登録に失敗したらフラグを戻し、自己参照を切って `Closure` を解放する。
            // 戻さないと以後のホバーで二重起動とみなされ再試行できない（codex 指摘、PR #1020）。
            ENTRIES.with(|cell| {
                if let Some(entry) = cell.borrow_mut().get_mut(&mount_id) {
                    entry.raf_watchdog_running = false;
                }
            });
            *slot.borrow_mut() = None;
        }
    }

    /// ホバーの出入りの反映。全再構築せず `p` の文だけを書き換える（#844。要素を作り直すと疑似の `dragleave` が飛び、
    /// `dragover` を取りこぼしうる）。出入りは案内・状態・失敗の文だけを変え、一覧の行数も effect の照合も変えない。
    fn hover(applier: &Applier<DragDropState>, update: fn(&mut DragDropState)) {
        applier.apply_in_place(update, |root, s| {
            fandhe_platform_web::patch_paragraphs(root, &paragraphs(s))
        });
    }

    /// `dragenter`/`dragover` 共有ハンドラ。既定動作を止め、ドロップ可能を示す
    /// カーソルにし、ホバー未開始のときだけ [`begin_hover`] を送る（モジュール doc
    /// 「ホバー中の抑止」節参照）。
    ///
    /// ファイルを含まないドラッグ（テキスト選択等）は `prevent_default` も
    /// [`begin_hover`] も行わず無視する。ここで `prevent_default` すると
    /// document がそのドラッグの有効な drop target になってしまい、離した際に
    /// `drop` イベントが発火する。`handle_drop` はファイル種別の項目のみを
    /// 候補にするため、ファイルが 1 件も無いドロップは 0 件の読み取り結果となり
    /// 「受け取れるファイルがありませんでした」という誤った失敗表示になる
    /// （PR #1020 レビュー指摘）。
    fn handle_hover(mount_id: u64, event: Event, applier: &Applier<DragDropState>) {
        let event: DragEvent = event.unchecked_into();
        let Some(dt) = event.data_transfer() else {
            return;
        };
        if !has_file_item(&dt) {
            return;
        }
        event.prevent_default();
        dt.set_drop_effect("copy");
        // 監視タイマー（[`handle_watchdog`]）が「セッション終了」と誤判定しない
        // よう、ホバー中かどうかに関わらず毎回時刻を更新する。
        let now = now_ms();
        let (already_hovering, raf_watchdog_fallback) = ENTRIES.with(|cell| {
            let mut map = cell.borrow_mut();
            let Some(entry) = map.get_mut(&mount_id) else {
                return (false, false);
            };
            entry.last_dragover_ms = now;
            (entry.hovering, entry.raf_watchdog_fallback)
        });
        if already_hovering {
            return;
        }
        ENTRIES.with(|cell| {
            if let Some(entry) = cell.borrow_mut().get_mut(&mount_id) {
                entry.hovering = true;
            }
        });
        // `setInterval` 監視が使えない環境では、ホバー開始のこのタイミングで
        // `requestAnimationFrame` 監視ループを起動する（常時回さずホバー中だけ
        // 動かす、[`schedule_raf_watchdog`] 参照、codex 指摘 PR #1020）。
        if raf_watchdog_fallback {
            schedule_raf_watchdog(mount_id, applier.clone());
        }
        hover(applier, begin_hover);
    }

    /// `hovering` フラグを `false` へ倒し、直前の値を返す（[`handle_leave`]/
    /// [`handle_keydown`] 共通、モジュール doc「取り消し判定」節参照）。
    fn take_hovering(mount_id: u64) -> bool {
        ENTRIES.with(|cell| {
            let mut map = cell.borrow_mut();
            let Some(entry) = map.get_mut(&mount_id) else {
                return false;
            };
            std::mem::take(&mut entry.hovering)
        })
    }

    /// `dragleave` ハンドラ。`relatedTarget` が無く、かつポインター座標が
    /// ビューポート外にあるときだけ取り消しとみなす（モジュール doc
    /// 「取り消し判定」節参照。再描画由来の疑似 leave を区別するため）。
    fn handle_leave(mount_id: u64, event: Event, applier: &Applier<DragDropState>) {
        let event: MouseEvent = event.unchecked_into();
        if event.related_target().is_some() {
            return;
        }
        if !is_outside_viewport(event.client_x(), event.client_y()) {
            return;
        }
        if take_hovering(mount_id) {
            hover(applier, cancel_hover);
        }
    }

    /// `keydown` ハンドラ。`Escape` のときだけ、`hovering` が残っていれば
    /// [`cancel_hover`] を送る（モジュール doc「Esc によるドラッグ取り消し」節参照）。
    /// `dragend` に頼らない理由は同節参照（OS 側が起点の外部ドラッグでは
    /// 文書にドラッグ元が無く `dragend` が届かない）。`drop` 成立時は
    /// `handle_drop` が既に `hovering` を `false` へ倒しているため、
    /// ドロップ後に Esc が押されても何もしない（再入防止）。
    fn handle_keydown(mount_id: u64, event: Event, applier: &Applier<DragDropState>) {
        let event: KeyboardEvent = event.unchecked_into();
        if event.key() != "Escape" {
            return;
        }
        if take_hovering(mount_id) {
            hover(applier, cancel_hover);
        }
    }

    /// `setInterval` から定期的に呼ばれる監視ハンドラ。OS 側が起点の外部ドラッグ
    /// （Finder/エクスプローラ等）を Esc で取り消すと、文書に `keydown` が届くとは
    /// 限らず（ネイティブドラッグ中は OS がキー入力を横取りすることがある）、
    /// `dragleave` もポインターが動いていなければビューポート内判定のまま無視される
    /// ため、[`handle_keydown`]/[`handle_leave`] のどちらにも掛からず `hovering` が
    /// 残り続け得る（codex 指摘、PR #1020）。`dragover` はホバー中 UA が
    /// 継続的に（数百 ms 間隔で）発火させ続ける仕様のため、一定時間
    /// （[`DRAGOVER_STALE_MS`]）途切れたら、経路に依存しない最終防波堤として
    /// セッション終了（取り消し含む）とみなし `hovering` を倒す。
    ///
    /// ponytail: 固定しきい値によるヒューリスティック。`DRAGOVER_STALE_MS` より
    /// `dragover` の発火間隔が長い環境では、実際はまだホバー中のドラッグを
    /// 誤って取り消し扱いにし得る（次の `dragover` で [`handle_hover`] が
    /// 再び `begin_hover` を送り直すため実害は表示のちらつきに留まる）。しきい値の
    /// 妥当性は実機確認で調整する（out-of-scope-tracking.md 対象、実機確認は
    /// 人間担当）。
    fn handle_watchdog(mount_id: u64, applier: &Applier<DragDropState>) {
        let stale = ENTRIES.with(|cell| {
            cell.borrow()
                .get(&mount_id)
                .map(|e| e.hovering && now_ms() - e.last_dragover_ms > DRAGOVER_STALE_MS)
                .unwrap_or(false)
        });
        if stale && take_hovering(mount_id) {
            hover(applier, cancel_hover);
        }
    }

    /// `drop` ハンドラ。`DataTransfer` の中身が消える前に候補一覧を同期で確定させ、
    /// 世代を払い出してから非同期で 1 件ずつ読む（モジュール doc「世代管理」節参照）。
    fn handle_drop(mount_id: u64, event: Event, applier: &Applier<DragDropState>) {
        let event: DragEvent = event.unchecked_into();
        // ファイルを含まないドロップ（テキスト等）は受け取りの対象外。状態を変えず、
        // 既定動作も止めずに返す（失敗として表示しない、契約表 6・codex 指摘 PR #1020）。
        // `drop` 時点の `types` はどのブラウザでも確定している（[`has_file_item`] 参照）。
        if !event.data_transfer().is_some_and(|dt| has_file_item(&dt)) {
            if take_hovering(mount_id) {
                hover(applier, cancel_hover);
            }
            return;
        }
        event.prevent_default();
        ENTRIES.with(|cell| {
            if let Some(entry) = cell.borrow_mut().get_mut(&mount_id) {
                entry.hovering = false;
            }
        });

        // 上限・超過件数はファイル種別（`kind() == "file"`）の項目数だけを基準に決め、保持する候補は先頭
        // MAX_DROP_FILES 件に絞る（`crate::web::collect_candidates`、PR #1020 レビュー指摘・codex 指摘）。
        let (candidates, overflow) = event
            .data_transfer()
            .map(|dt| {
                let (candidates, total) = collect_candidates(&dt);
                (candidates, total.saturating_sub(MAX_DROP_FILES))
            })
            .unwrap_or_default();
        let generation = ENTRIES.with(|cell| {
            let mut map = cell.borrow_mut();
            let entry = map.entry(mount_id).or_default();
            entry.generation = entry.generation.wrapping_add(1);
            entry.generation
        });

        applier.apply(move |s| begin_drop_read(s, generation));

        let applier = applier.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let mut items = Vec::new();
            for candidate in candidates.into_iter().take(MAX_DROP_FILES) {
                items.push(into_drop_item(read_candidate(candidate).await));
                if !is_latest(mount_id, generation) {
                    break;
                }
            }
            items.extend(overflow_item(overflow));
            applier.apply(move |s| {
                if is_current_generation(s, generation) {
                    finish_drop_with_overflow(s, items, overflow);
                    // finish_drop_with_overflow は s.hovering を無条件で false に
                    // 倒す。だがこの完了は非同期（読み取り中）に届くため、その間に
                    // 別のファイルが文書上へドラッグされ始めていると、Entry.hovering
                    // （dragover 間引き用のローカル真値）は既に true になっている。
                    // ここで再同期しないと、Entry.hovering == true のため以後の
                    // dragover が begin_hover を呼ばず（handle_hover の間引き）、
                    // 実際にはホバー中なのに s.hovering == false のまま固着する
                    // （codex 指摘、PR #1020）。
                    if is_hovering(mount_id) {
                        begin_hover(s);
                    }
                }
            });
        });
    }

    /// `mount_with_effect` へ渡す effect。`drag_drop` 画面のホバー・ドロップ検知を
    /// 継続駆動する。要求フラグを持たない画面（ホバー・ドロップはユーザー操作
    /// そのもの）のため、「[`ENTRIES`] に既にエントリがあれば以降は初期化しない」
    /// という形で「処理すべき要求が無ければ何もしない」契約を満たす
    /// （`fandhe-cap-tilt-motion` の wasm32 版 `tilt_ball_effect` と同じ考え方）。
    pub fn drag_drop_effect(_state: &DragDropState, applier: &Applier<DragDropState>) {
        on_mount_release("drag-drop", release_mount);
        let mount_id = applier.mount_id();
        let already_initialized = ENTRIES.with(|cell| cell.borrow().contains_key(&mount_id));
        if already_initialized {
            return;
        }
        register(mount_id, applier.clone());
    }
}

#[cfg(target_arch = "wasm32")]
pub use web_screen::drag_drop_effect;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    use std::sync::Mutex;

    /// ホバーの出入りを `p` の書き換えだけで済ませても、全再構築と同じ表示になる（#844）。一覧の行も文書順に残る。
    #[test]
    fn hover_patch_matches_full_render() {
        use fandhe_core::render_headless;
        use fandhe_core::screens::drag_drop::{
            DragDropState, DropItem, begin_hover, cancel_hover, current_screen, finish_drop,
        };
        let full = |s: &DragDropState| render_headless(&current_screen(s), s);
        let mut s = DragDropState::default();
        let item = |name: &str| DropItem {
            name: name.into(),
            result: Ok(3),
        };
        finish_drop(&mut s, vec![item("a"), item("b")]);
        for update in [begin_hover as fn(&mut DragDropState), cancel_hover] {
            let before = paragraphs(&s);
            update(&mut s);
            assert_ne!(paragraphs(&s), before);
            assert_eq!(paragraphs(&s).len(), before.len());
            assert_eq!(paragraphs(&s), full(&s)[1..]);
        }
        assert!(paragraphs(&s)[3].starts_with('a'), "{:?}", paragraphs(&s));
    }

    /// `drive` のドロップ経路はプロセス全体で共有の [`LATEST_GENERATION`] と
    /// [`ACTIVE_READERS`] を使う。実運用ではドラッグ & ドロップ画面はプロセスに
    /// 1 つしか無いため競合しないが、`cargo test` の既定並列実行では別テストの
    /// ドロップが世代を追い越して読み取りを途中で打ち切らせ得る。ドロップ経路を
    /// 使うテストはこのロックで直列化する（ロック自体はテスト専用）。
    static DRIVE_TEST_LOCK: Mutex<()> = Mutex::new(());

    /// DOM 出力の画面の解放（#1635）: 積んだ後始末をすべて 1 回ずつ行い、行を消す。2 回目は何もしない。
    #[test]
    fn release_mount_undoes_everything_once_and_removes_row() {
        use std::cell::Cell;
        use std::rc::Rc;

        let calls = Rc::new(Cell::new(0));
        let undo = |calls: &Rc<Cell<u32>>| -> Box<dyn FnOnce()> {
            let calls = calls.clone();
            Box::new(move || calls.set(calls.get() + 1))
        };
        ENTRIES.with(|m| {
            m.borrow_mut().insert(
                7,
                Entry {
                    undo: vec![undo(&calls), undo(&calls)],
                    ..Entry::default()
                },
            )
        });

        release_mount(7);
        assert_eq!(calls.get(), 2, "リスナーと監視の両方を外す");
        assert!(ENTRIES.with(|m| !m.borrow().contains_key(&7)), "行を消す");

        release_mount(7);
        assert_eq!(calls.get(), 2, "2 回目は何もしない");
    }

    /// ホバーの終わりの判定は単調時計で測る（#1589）。壁時計 `Date.now()` は時刻合わせで戻ると差が負になり、
    /// 監視がホバーを倒せなくなる。wasm32 のテストは CI で走らないため、本ファイルの source で確かめる。
    #[test]
    fn hover_watchdog_uses_monotonic_clock() {
        let src = include_str!("driver.rs");
        // この行自体に一致しないよう、探す文字列を分けて書く。
        assert!(
            !src.contains(concat!("Date", "::now")),
            "壁時計で経過時間を測っている"
        );
        assert!(src.contains(concat!("now_ms() - e.", "last_dragover_ms")));
        assert!(src.contains(concat!("let now = ", "now_ms();")));
    }

    fn lock_drive_test() -> std::sync::MutexGuard<'static, ()> {
        DRIVE_TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn sender_with_channel() -> (
        CompletionSender<DragDropState>,
        std::sync::mpsc::Receiver<fandhe_runtime::Completion<DragDropState>>,
    ) {
        struct NoopWaker;
        impl fandhe_runtime::RepaintWaker for NoopWaker {
            fn wake(&self) {}
            fn wake_after(&self, _: std::time::Duration) {}
        }
        let (tx, rx) = std::sync::mpsc::channel();
        (
            CompletionSender::new(tx, std::sync::Arc::new(NoopWaker)),
            rx,
        )
    }

    fn write_temp_file(contents: &[u8]) -> std::path::PathBuf {
        // 並列実行のテスト同士が同じ時刻で同名ファイルを奪い合わないよう連番を含める。
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let mut path = std::env::temp_dir();
        path.push(format!(
            "fandhe-cap-drag-drop-test-{}-{}-{}",
            std::process::id(),
            seq,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::write(&path, contents).expect("一時ファイルを書ける");
        path
    }

    fn apply(
        rx: &std::sync::mpsc::Receiver<fandhe_runtime::Completion<DragDropState>>,
        state: &mut DragDropState,
    ) {
        let completion = rx.recv().expect("完了が送られているはず");
        completion(state);
    }

    /// ドロップ経路専用。[`drive`] はドロップ時、世代確定（同期）→ 読み取りスレッドの
    /// 読み取り完了（非同期）の 2 件を順に送る（モジュール doc・[`drive`] 参照）。
    /// 2 件目の `recv` はワーカースレッドの完了を待ってブロックする。
    fn apply_drop(
        rx: &std::sync::mpsc::Receiver<fandhe_runtime::Completion<DragDropState>>,
        state: &mut DragDropState,
    ) {
        apply(rx, state); // 世代確定
        apply(rx, state); // 読み取り結果の反映
    }

    /// 読み取りスレッドが上限まで埋まっている間のドロップは、待たせずに失敗を返す
    /// （応答しない読み取りが残っていても表示が「読み込んでいます…」で固まらない）。
    #[test]
    fn drop_while_readers_are_full_fails_immediately() {
        let _guard = lock_drive_test();
        let held: Vec<ReaderSlot> = (0..MAX_READERS)
            .map(|_| ReaderSlot::acquire().expect("上限までは確保できる"))
            .collect();
        assert!(ReaderSlot::acquire().is_none());

        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();
        let before = LATEST_GENERATION.load(Ordering::SeqCst);
        let path = write_temp_file(b"hello");
        drive(&state, &sender, false, vec![Some(path.clone())]);
        apply(&rx, &mut state); // 失敗の文言だけが 1 件届く

        assert_eq!(state.error, format!("{FAILED_PREFIX}{BUSY_REASON}"));
        // 読み込み中のドロップを無効にしない（世代を進めない）。
        assert_eq!(LATEST_GENERATION.load(Ordering::SeqCst), before);
        assert!(rx.try_recv().is_err());

        drop(held);
        assert!(ReaderSlot::acquire().is_some());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn regular_file_drop_reports_success_status() {
        let _guard = lock_drive_test();
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();
        let path = write_temp_file(b"hello");

        drive(&state, &sender, false, vec![Some(path.clone())]);
        apply_drop(&rx, &mut state);

        assert_eq!(state.status, "1 件受け取りました");
        assert!(state.error.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn folder_drop_reports_failure_with_reason() {
        let _guard = lock_drive_test();
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();
        let dir = std::env::temp_dir();

        drive(&state, &sender, false, vec![Some(dir)]);
        apply_drop(&rx, &mut state);

        assert!(!state.error.is_empty());
        assert!(
            state.items[0]
                .result
                .as_ref()
                .unwrap_err()
                .contains("フォルダ")
        );
    }

    #[test]
    fn oversized_file_drop_reports_size_limit_reason() {
        let _guard = lock_drive_test();
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();
        let path = write_temp_file(&vec![0u8; fandhe_device::drag_drop::MAX_FILE_BYTES + 1]);

        drive(&state, &sender, false, vec![Some(path.clone())]);
        apply_drop(&rx, &mut state);

        assert!(state.items[0].result.as_ref().unwrap_err().contains("MiB"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missing_path_or_none_reports_failure() {
        let _guard = lock_drive_test();
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();

        drive(&state, &sender, false, vec![None]);
        apply_drop(&rx, &mut state);

        assert!(state.items[0].result.is_err());
    }

    #[test]
    fn mixed_success_and_failure_reports_partial_error_not_success() {
        let _guard = lock_drive_test();
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();
        let ok_path = write_temp_file(b"ok");

        drive(&state, &sender, false, vec![Some(ok_path.clone()), None]);
        apply_drop(&rx, &mut state);

        assert!(state.status.is_empty());
        assert!(state.error.contains("2 件中 1 件"));
        let _ = std::fs::remove_file(&ok_path);
    }

    #[test]
    fn only_the_file_past_the_limit_becomes_too_many() {
        let _guard = lock_drive_test();
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();
        let paths: Vec<Option<std::path::PathBuf>> = (0..=MAX_DROP_FILES)
            .map(|_| Some(write_temp_file(b"")))
            .collect();

        drive(&state, &sender, false, paths.clone());
        apply_drop(&rx, &mut state);

        assert_eq!(state.items.len(), MAX_DROP_FILES + 1);
        assert!(state.items[MAX_DROP_FILES - 1].result.is_ok());
        assert!(
            state.items[MAX_DROP_FILES]
                .result
                .as_ref()
                .unwrap_err()
                .contains("一度に受け取れるのは")
        );

        for path in paths.into_iter().flatten() {
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn large_overflow_is_collapsed_into_a_single_too_many_item() {
        let _guard = lock_drive_test();
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();
        // MAX_DROP_FILES を大きく超える件数でも、超過分を 1 件ずつ DropItem 化
        // せず 1 件へ集約することを確認する（codex 指摘 #1018 対応）。
        let overflow = 500;
        let paths: Vec<Option<std::path::PathBuf>> = (0..MAX_DROP_FILES + overflow)
            .map(|_| Some(write_temp_file(b"")))
            .collect();

        drive(&state, &sender, false, paths.clone());
        apply_drop(&rx, &mut state);

        assert_eq!(state.items.len(), MAX_DROP_FILES + 1);
        assert!(state.items[MAX_DROP_FILES - 1].result.is_ok());
        let overflow_item = &state.items[MAX_DROP_FILES];
        assert!(
            overflow_item
                .result
                .as_ref()
                .unwrap_err()
                .contains("一度に受け取れるのは")
        );
        assert!(overflow_item.name.contains(&overflow.to_string()));

        for path in paths.into_iter().flatten() {
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn hovering_true_while_not_hovering_sends_begin() {
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();

        drive(&state, &sender, true, vec![]);
        apply(&rx, &mut state);

        assert!(state.hovering);
    }

    #[test]
    fn hovering_false_while_hovering_and_no_drop_sends_cancel() {
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();
        begin_hover(&mut state);

        drive(&state, &sender, false, vec![]);
        apply(&rx, &mut state);

        assert!(!state.hovering);
        assert_eq!(
            state.status,
            fandhe_core::screens::drag_drop::CANCELLED_STATUS
        );
    }

    #[test]
    fn hovering_false_while_hovering_with_drop_finishes_not_cancels() {
        let _guard = lock_drive_test();
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();
        begin_hover(&mut state);
        let path = write_temp_file(b"x");

        drive(&state, &sender, false, vec![Some(path.clone())]);
        apply_drop(&rx, &mut state);

        assert_ne!(
            state.status,
            fandhe_core::screens::drag_drop::CANCELLED_STATUS
        );
        assert!(!state.hovering);
        let _ = std::fs::remove_file(&path);
    }

    /// レビュー指摘（Issue #1018 High）再発防止: ドロップ直後の次フレームは
    /// 既にホバー一覧が空（本 crate の `driver.rs` モジュール doc の
    /// egui-winit 0.33.3 挙動）になる。読み取りワーカーがまだ完了していない
    /// 間にこのフレームが来ても、`begin_drop_read` が世代確定と同時に
    /// `state.hovering` を `false` へ倒し済みなら `drive` の「hovering=false
    /// かつ state.hovering=true」分岐（cancel_hover 送出）は発火しない。
    /// バックグラウンド読み取りの実時間に依存させないよう、`drive`（の
    /// 呼び出し）を経由せず `begin_drop_read` 適用直後の状態を直接組み立てて
    /// 検証する。
    #[test]
    fn drop_in_progress_next_frame_does_not_send_cancel() {
        let (sender, rx) = sender_with_channel();
        let mut state = DragDropState::default();
        begin_hover(&mut state);
        let generation = fandhe_core::screens::drag_drop::next_generation(&state);
        fandhe_core::screens::drag_drop::begin_drop_read(&mut state, generation);

        // 読み取りワーカーが終わる前の次フレーム: ホバー一覧は既に空。
        drive(&state, &sender, false, vec![]);

        assert!(!state.hovering);
        assert!(
            rx.try_recv().is_err(),
            "読み取り完了を待つ間に cancel_hover を送ってはいけない"
        );
    }

    #[test]
    fn no_change_sends_nothing() {
        let (sender, rx) = sender_with_channel();
        let state = DragDropState::default();

        drive(&state, &sender, false, vec![]);

        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn overflow_item_is_none_when_no_overflow() {
        assert_eq!(overflow_item(0), None);
    }

    #[test]
    fn overflow_item_reports_count_and_too_many_reason() {
        let item = overflow_item(3).expect("overflow > 0 は Some を返す");
        assert!(item.name.contains('3'));
        assert!(item.result.unwrap_err().contains("一度に受け取れるのは"));
    }

    /// Android 経路（[`item_from_fd`]）のテスト群。fd を模した一時ファイルを渡し、
    /// `code` ごとの分岐を検証する（本 crate の `ios.rs::build_item` のテストと同じ方針）。
    mod item_from_fd_tests {
        use super::*;

        fn temp_file(contents: &[u8]) -> File {
            // 並列のテスト同士が同じ時刻で同名を奪い合わないよう、プロセス内の連番も名前に含める（`write_temp_file` と同じ）。
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "fandhe-cap-drag-drop-android-test-{}-{}-{}",
                std::process::id(),
                seq,
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos()
            ));
            std::fs::write(&path, contents).expect("一時ファイルを書ける");
            let file = File::open(&path).expect("開ける");
            let _ = std::fs::remove_file(&path);
            file
        }

        #[test]
        fn code_zero_with_file_reads_content() {
            let file = temp_file(b"hello");
            let item = item_from_fd(0, Some(file), "a.txt".to_string());
            assert_eq!(item.name, "a.txt");
            assert_eq!(item.result, Ok(5));
        }

        #[test]
        fn code_one_is_folder_regardless_of_file() {
            let item = item_from_fd(1, None, "dir".to_string());
            assert_eq!(item.name, "dir");
            assert_eq!(item.result.unwrap_err(), DropError::Folder.to_string());
        }

        #[test]
        fn code_two_is_unreadable() {
            let item = item_from_fd(2, None, "".to_string());
            assert_eq!(item.result.unwrap_err(), DropError::Unreadable.to_string());
        }

        #[test]
        fn unknown_code_is_unreadable_not_success() {
            let file = temp_file(b"hello");
            let item = item_from_fd(99, Some(file), "a.txt".to_string());
            assert_eq!(
                item.result.unwrap_err(),
                DropError::Unreadable.to_string(),
                "契約表 6: 未知の code を成功へ丸めない"
            );
        }

        #[test]
        fn code_zero_without_file_is_unreadable() {
            // 契約違反（code=0 なのに fd 取得失敗）でも成功へ丸めない。
            let item = item_from_fd(0, None, "a.txt".to_string());
            assert_eq!(item.result.unwrap_err(), DropError::Unreadable.to_string());
        }
    }

    /// iOS 経路（[`drive_events`]）のテスト群。`crate::drop_session` を経由せず、
    /// [`DropEvent`] を直接組み立てて渡す（イベント生成側の分岐網羅は
    /// `drop_session.rs` のテストが担う）。
    mod drive_events_tests {
        use super::*;

        #[test]
        fn began_then_finished_reports_success_count() {
            let (sender, rx) = sender_with_channel();
            let mut state = DragDropState::default();

            drive_events(
                &sender,
                vec![
                    DropEvent::Began(1),
                    DropEvent::Finished {
                        session: 1,
                        items: vec![DroppedItem {
                            name: "a.txt".to_string(),
                            result: Ok(10),
                        }],
                        overflow: 0,
                    },
                ],
            );
            apply(&rx, &mut state);
            apply(&rx, &mut state);

            assert_eq!(state.status, "1 件受け取りました");
        }

        #[test]
        fn partial_failure_reports_count_based_error() {
            let (sender, rx) = sender_with_channel();
            let mut state = DragDropState::default();

            drive_events(
                &sender,
                vec![
                    DropEvent::Began(1),
                    DropEvent::Finished {
                        session: 1,
                        items: vec![
                            DroppedItem {
                                name: "a.txt".to_string(),
                                result: Ok(10),
                            },
                            DroppedItem {
                                name: "b".to_string(),
                                result: Err("フォルダは受け取れません".to_string()),
                            },
                        ],
                        overflow: 0,
                    },
                ],
            );
            apply(&rx, &mut state);
            apply(&rx, &mut state);

            assert!(state.error.contains("2 件中 1 件"));
        }

        /// `overflow > 0` のとき、集約行 1 件を `items` へ追加してから
        /// `finish_drop_with_overflow` へ渡す（コア側の「超過分は集約行として
        /// 既に含まれている」契約、実装計画 §2.3 参照）。
        #[test]
        fn finished_with_overflow_appends_aggregate_row() {
            let (sender, rx) = sender_with_channel();
            let mut state = DragDropState::default();

            drive_events(
                &sender,
                vec![
                    DropEvent::Began(1),
                    DropEvent::Finished {
                        session: 1,
                        items: vec![DroppedItem {
                            name: "a.txt".to_string(),
                            result: Ok(10),
                        }],
                        overflow: 3,
                    },
                ],
            );
            apply(&rx, &mut state);
            apply(&rx, &mut state);

            assert_eq!(state.items.len(), 2, "集約行が 1 件追加される");
            assert!(state.error.contains("4 件中 3 件"));
        }

        /// 古い `Finished`（差し替えられたセッションの完了通知）は捨てられる
        /// （契約表 2、`drive` の `is_current_generation` 照合と同じ判断）。
        #[test]
        fn stale_session_finished_is_discarded() {
            let (sender, rx) = sender_with_channel();
            let mut state = DragDropState::default();

            drive_events(&sender, vec![DropEvent::Began(1), DropEvent::Began(2)]);
            apply(&rx, &mut state); // Began(1)
            apply(&rx, &mut state); // Began(2)
            assert!(is_current_generation(&state, 2));

            drive_events(
                &sender,
                vec![DropEvent::Finished {
                    session: 1,
                    items: vec![DroppedItem {
                        name: "stale.txt".to_string(),
                        result: Ok(1),
                    }],
                    overflow: 0,
                }],
            );
            apply(&rx, &mut state);

            assert!(state.items.is_empty(), "古い世代の結果は反映されない");
        }

        #[test]
        fn hover_true_sends_begin_hover() {
            let (sender, rx) = sender_with_channel();
            let mut state = DragDropState::default();

            drive_events(&sender, vec![DropEvent::Hover(true)]);
            apply(&rx, &mut state);

            assert!(state.hovering);
        }

        /// ドロップ無しのホバー取り消しはキャンセル表示になる。
        #[test]
        fn hover_false_without_drop_shows_cancelled_status() {
            let (sender, rx) = sender_with_channel();
            let mut state = DragDropState::default();
            begin_hover(&mut state);

            drive_events(&sender, vec![DropEvent::Hover(false)]);
            apply(&rx, &mut state);

            assert!(!state.hovering);
            assert_eq!(
                state.status,
                fandhe_core::screens::drag_drop::CANCELLED_STATUS
            );
        }

        /// `Began` の直後に届く `Hover(false)`（ドロップ自体で領域外イベントが
        /// 追随するケース）では `CANCELLED_STATUS` にならない（`begin_drop_read` が
        /// 既に `reading=true` へ倒しているため、`cancel_hover` の既存契約
        /// （`state.reading` 中は status を上書きしない）に委譲する）。
        #[test]
        fn hover_false_after_began_does_not_overwrite_reading_status() {
            let (sender, rx) = sender_with_channel();
            let mut state = DragDropState::default();
            begin_hover(&mut state);

            drive_events(&sender, vec![DropEvent::Began(1), DropEvent::Hover(false)]);
            apply(&rx, &mut state); // Began
            apply(&rx, &mut state); // Hover(false)

            assert!(state.reading);
            assert!(state.status.is_empty());
        }

        #[test]
        fn empty_finished_is_reported_as_failure() {
            let (sender, rx) = sender_with_channel();
            let mut state = DragDropState::default();

            drive_events(
                &sender,
                vec![
                    DropEvent::Began(1),
                    DropEvent::Finished {
                        session: 1,
                        items: vec![],
                        overflow: 0,
                    },
                ],
            );
            apply(&rx, &mut state);
            apply(&rx, &mut state);

            assert!(state.status.is_empty());
            assert!(!state.error.is_empty());
        }
    }
}
