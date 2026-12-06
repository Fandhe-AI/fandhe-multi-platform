//! WinRT 非同期操作の完了をワーカーのキューへ積む部品（契約表 11）。
//!
//! 直列キューのワーカー上で `.get()` により完了を待たず、`SetCompleted` のコールバックから命令をキューへ積む。
//! camera-preview-stream・video-capture など、WinRT の非同期操作を世代照合つきで進める機能が共用する。
//! 命令型 `C` は呼び出し側が決める（この部品は機能の型を知らない）。
//!
//! - `Ok(info)`: 操作は動いている。完了（取り消し・失敗を含む）は OS が終わりを示した後に 1 回だけ届く。
//!   呼び出し側は届くまで資源を持つ
//! - `Err`: OS の操作を受け取れなかった。すぐ資源を閉じてよい
//! - 完了通知の登録だけが失敗しても `Err` は返さず、プロセスに 1 本の監視役が `Status()` で終わりを確かめてから積む。
//!   状態を読めない間は積まない（`docs/architecture/windows-winrt-async.md`）

mod watch;

use std::sync::mpsc::Sender;

use windows::core::{HRESULT, Interface, Result, RuntimeType};
use windows_future::{
    AsyncActionCompletedHandler, AsyncOperationCompletedHandler, AsyncStatus, IAsyncAction,
    IAsyncInfo, IAsyncOperation,
};

use watch::{Once, Watch};

/// `E_FAIL`（完了が成功以外で、OS が理由を返さないときの代用）。
const E_FAIL: i32 = 0x8000_4005_u32 as i32;

/// 登録に失敗した操作の監視役。
static WATCH: Watch = Watch::new();

/// `IAsyncOperation` の完了を `wrap` で命令（`C`）にしてキューへ積む。待たない。
pub fn spawn<C: Send + 'static, T: RuntimeType + 'static>(
    op: Result<IAsyncOperation<T>>,
    tx: &Sender<C>,
    wrap: impl Fn(Result<T>) -> C + Send + 'static,
) -> Result<IAsyncInfo> {
    let op = op?;
    // 取れない操作は監視役も状態を読めない（`Status` も同じ変換をする）。
    let info: IAsyncInfo = op.cast()?;
    let once = deliver_once(tx, wrap);
    let notified = once.clone();
    let registered = op.SetCompleted(&AsyncOperationCompletedHandler::new(move |op, status| {
        notified.fire(|| match op.ok() {
            Ok(op) => result(status, || op.GetResults()),
            Err(_) => Err(HRESULT(E_FAIL).into()),
        });
        Ok(())
    }));
    let watched = op.clone();
    WATCH.after_register(
        registered,
        once,
        move || watched.Status().map(|s| s.0),
        move |s| result(AsyncStatus(s), || op.GetResults()),
    );
    WATCH.ensure_thread();
    Ok(info)
}

/// `IAsyncAction` 版の [`spawn`]。
pub fn spawn_action<C: Send + 'static>(
    op: Result<IAsyncAction>,
    tx: &Sender<C>,
    wrap: impl Fn(Result<()>) -> C + Send + 'static,
) -> Result<IAsyncInfo> {
    let op = op?;
    let info: IAsyncInfo = op.cast()?;
    let once = deliver_once(tx, wrap);
    let notified = once.clone();
    let registered = op.SetCompleted(&AsyncActionCompletedHandler::new(move |op, status| {
        notified.fire(|| match op.ok() {
            Ok(op) => result(status, || op.GetResults()),
            Err(_) => Err(HRESULT(E_FAIL).into()),
        });
        Ok(())
    }));
    let watched = op.clone();
    WATCH.after_register(
        registered,
        once,
        move || watched.Status().map(|s| s.0),
        move |s| result(AsyncStatus(s), || op.GetResults()),
    );
    WATCH.ensure_thread();
    Ok(info)
}

/// 結果を `wrap` で命令にしてキューへ積む口（1 回だけ）。受信側（ワーカー）が終わっていれば捨てる。
fn deliver_once<C: Send + 'static, R: 'static>(
    tx: &Sender<C>,
    wrap: impl Fn(R) -> C + Send + 'static,
) -> std::sync::Arc<Once<R>> {
    let tx = tx.clone();
    Once::new(move |r| {
        let _ = tx.send(wrap(r));
    })
}

/// 終わった操作の結果。失敗・取り消しは成功にしない（理由が取れなければ E_FAIL）。
fn result<R>(status: AsyncStatus, results: impl FnOnce() -> Result<R>) -> Result<R> {
    if status == AsyncStatus::Completed {
        results()
    } else {
        Err(results().err().unwrap_or_else(|| HRESULT(E_FAIL).into()))
    }
}
