//! Android 向けファイルの関連付け受信（Issue #451）。`driver::platform_file_association` の Android 分岐から使われる。
//!
//! 形は `docs/architecture/android-file-association-read.md` が正。別プロセスの読み手（Java の `FileReadService`）が読み、
//! 本体の `FileAssociationHelper`（直列キュー `FileReadQueue`）が名前・サイズ・先頭だけを [`nativeOnResult`] で渡す。
//! fd も中身も Rust へは来ない。本モジュールは JNI の橋渡しと、結果の符号から [`FileInbox`] への写像だけを持つ。
//!
//! JNI 署名は `FileAssociationHelper.java` の native 宣言と本ファイルの 2 か所で一致させる（本 crate を選んだアプリにだけ
//! Java が入るので no-op スタブは要らない、#1194）。上限などの定数は Rust を正にし、Java は JNI で読んで読み手へ渡す（類型 5）。
//! 名前・中身はログへ出さない。
//!
//! [`nativeOnResult`]: Java_com_fandhe_platform_FileAssociationHelper_nativeOnResult

use crate::contract::{FileAssociation, FileInbox, FileSnapshot, OpenFailure};
#[cfg(target_os = "android")]
use crate::contract::{HEAD_BYTES, MAX_NAME_BYTES, accepts};
use crate::error::FileAssociationError;
#[cfg(target_os = "android")]
use fandhe_device::file_picker::MAX_FILE_BYTES;

/// 受け口（プロセス全体で 1 つ）。UI ができる前（コールドスタート）に届いた結果もここに溜まる。
static INBOX: FileInbox = FileInbox::new();

// 結果の符号。`FileReadQueue.java` の `RESULT_*` と一致させる。
const RESULT_OK: i32 = 0;
const RESULT_REJECTED: i32 = 1;
const RESULT_TOO_LARGE: i32 = 2;
const RESULT_UNREADABLE: i32 = 3;
const RESULT_FOLDER: i32 = 4;

/// 結果の符号を受け口へ写す。プロセス境界を越えた値なので、成功でも名前・サイズを検査する
/// （名前なし・負のサイズの成功は受理にしない）。未知の符号は `Unreadable`。
fn record_result(
    inbox: &FileInbox,
    code: i32,
    name: Option<&str>,
    size: i64,
    head: &[u8],
    now_ms: u64,
) {
    match code {
        RESULT_OK => match (name, usize::try_from(size)) {
            (Some(name), Ok(size)) => inbox.record_read(name, size, head, now_ms),
            _ => inbox.record_failure(OpenFailure::Unreadable),
        },
        RESULT_REJECTED => inbox.reject(),
        RESULT_TOO_LARGE => inbox.record_failure(OpenFailure::TooLarge),
        RESULT_FOLDER => inbox.record_failure(OpenFailure::Folder),
        _ => inbox.record_failure(OpenFailure::Unreadable),
    }
}

/// 受信時刻（UNIX ms）。エポック前なら 0。
#[cfg(target_os = "android")]
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(target_os = "android")]
fn opt_string(env: &mut jni::Env<'_>, s: &jni::objects::JString<'_>) -> Option<String> {
    if s.is_null() {
        None
    } else {
        s.try_to_string(env).ok()
    }
}

/// `FileAssociationHelper.nativeAccepts(String, String)`。読み手が返した名前と MIME を共通層の [`accepts`] で判定する。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`EnvUnowned::with_env` が JNI アタッチメントの安全な取り扱い
/// （`catch_unwind` による panic の遮断込み）を担う。`#[no_mangle]` は JNI 命名規約上の固定シンボル名。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_FileAssociationHelper_nativeAccepts<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    name: jni::objects::JString<'caller>,
    mime: jni::objects::JString<'caller>,
) -> jni::sys::jboolean {
    let outcome = unowned_env.with_env(|env| -> Result<bool, jni::errors::Error> {
        let name = opt_string(env, &name);
        let mime = opt_string(env, &mime);
        Ok(accepts(name.as_deref(), mime.as_deref()))
    });
    matches!(outcome.into_outcome(), jni::Outcome::Ok(true))
}

/// `FileAssociationHelper.nativeMaxFileBytes()`。読み手へ渡す上限（`MAX_FILE_BYTES`）。
///
/// # Safety
/// この関数自体は `unsafe` 操作を含まない。`#[no_mangle]` は JNI 命名規約上の固定シンボル名。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_FileAssociationHelper_nativeMaxFileBytes(
    _env: *mut core::ffi::c_void,
    _class: *mut core::ffi::c_void,
) -> jni::sys::jlong {
    MAX_FILE_BYTES as jni::sys::jlong
}

/// `FileAssociationHelper.nativeHeadBytes()`。読み手が返す先頭のバイト数（[`HEAD_BYTES`]）。
///
/// # Safety
/// `nativeMaxFileBytes` と同じ。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_FileAssociationHelper_nativeHeadBytes(
    _env: *mut core::ffi::c_void,
    _class: *mut core::ffi::c_void,
) -> jni::sys::jlong {
    HEAD_BYTES as jni::sys::jlong
}

/// `FileAssociationHelper.nativeMaxNameBytes()`。binder に載せる名前の上限（[`MAX_NAME_BYTES`]）。
///
/// # Safety
/// `nativeMaxFileBytes` と同じ。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_FileAssociationHelper_nativeMaxNameBytes(
    _env: *mut core::ffi::c_void,
    _class: *mut core::ffi::c_void,
) -> jni::sys::jlong {
    MAX_NAME_BYTES as jni::sys::jlong
}

/// `FileAssociationHelper.nativeOnResult(int, String, long, byte[])`。1 件の結果を受け口へ記録し、次フレームを起こす（類型 4）。
/// 先頭は配列長を確かめてから [`HEAD_BYTES`] までだけ写す（長い配列を丸ごと複製しない）。
///
/// # Safety
/// `nativeAccepts` と同じ。
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
extern "system" fn Java_com_fandhe_platform_FileAssociationHelper_nativeOnResult<'caller>(
    mut unowned_env: jni::EnvUnowned<'caller>,
    _class: jni::objects::JClass<'caller>,
    code: jni::sys::jint,
    name: jni::objects::JString<'caller>,
    size: jni::sys::jlong,
    head: jni::objects::JByteArray<'caller>,
) {
    let outcome = unowned_env.with_env(|env| -> Result<(), jni::errors::Error> {
        let name = opt_string(env, &name);
        let mut buf = [0i8; HEAD_BYTES];
        let len = if head.is_null() {
            0
        } else {
            let len = head.len(env)?.min(HEAD_BYTES);
            head.get_region(env, 0, &mut buf[..len])?;
            len
        };
        let bytes: Vec<u8> = buf[..len].iter().map(|&b| b as u8).collect();
        record_result(&INBOX, code, name.as_deref(), size, &bytes, now_ms());
        Ok(())
    });
    // 取り出しに失敗しても、成功を装わずに失敗として記録する。
    if !matches!(outcome.into_outcome(), jni::Outcome::Ok(())) {
        record_result(&INBOX, RESULT_UNREADABLE, None, 0, &[], now_ms());
    }
    fandhe_runtime::request_repaint();
}

/// Android 向け `FileAssociation` 実装。`snapshot` は static 受け口の読み出しで常に成功する。
struct AndroidFileAssociation;

impl FileAssociation for AndroidFileAssociation {
    fn snapshot(&self) -> Result<FileSnapshot, FileAssociationError> {
        Ok(INBOX.snapshot())
    }
}

/// Android の実装を返す。
pub(crate) fn implementation() -> &'static dyn FileAssociation {
    &AndroidFileAssociation
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_codes_map_to_inbox() {
        let inbox = FileInbox::new();
        record_result(&inbox, RESULT_OK, Some("a.txt"), 3, b"abc", 5);
        let f = inbox.snapshot().latest.unwrap().unwrap();
        assert_eq!(
            (f.name.as_str(), f.size, f.head.as_slice()),
            ("a.txt", 3, &b"abc"[..])
        );
        for (code, want) in [
            (RESULT_TOO_LARGE, OpenFailure::TooLarge),
            (RESULT_FOLDER, OpenFailure::Folder),
            (RESULT_UNREADABLE, OpenFailure::Unreadable),
            (99, OpenFailure::Unreadable),
        ] {
            record_result(&inbox, code, None, 0, b"", 6);
            assert_eq!(inbox.snapshot().latest, Some(Err(want)), "{code}");
        }
        let before = inbox.snapshot().latest;
        record_result(&inbox, RESULT_REJECTED, None, 0, b"", 7);
        let snap = inbox.snapshot();
        assert_eq!((snap.latest, snap.rejected), (before, 1));
    }

    #[test]
    fn success_without_name_or_with_negative_size_is_not_accepted() {
        let inbox = FileInbox::new();
        record_result(&inbox, RESULT_OK, None, 1, b"a", 1);
        assert_eq!(inbox.snapshot().latest, Some(Err(OpenFailure::Unreadable)));
        record_result(&inbox, RESULT_OK, Some("a.txt"), -1, b"a", 2);
        assert_eq!(inbox.snapshot().latest, Some(Err(OpenFailure::Unreadable)));
    }
}
