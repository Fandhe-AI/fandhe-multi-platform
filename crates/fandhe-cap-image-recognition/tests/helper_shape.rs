//! Android の `ImageRecognitionHelper.java` の後始末と直列化を本文の形で確かめる（PR #1711 の指摘）。
//!
//! ML Kit・Bitmap・JNI の結果通知は JVM の代役で回せないため、`run` の本文の形を読む（#1693 と同じ）。
//! 設計は `docs/architecture/android-image-recognition.md` の 4・6 節。

const HELPER: &str =
    include_str!("../android/java/com/fandhe/platform/ImageRecognitionHelper.java");

/// `run` メソッドの本文（宣言からメソッドの閉じ括弧まで）。
fn run_body() -> &'static str {
    let start = HELPER.find("private static void run(").expect("run がある");
    let len = HELPER[start..]
        .find("\n    }\n")
        .expect("run の終わりがある");
    &HELPER[start..start + len]
}

/// 前の `process` の完了をワーカーの上で待ってから次の要求へ進む。共有の `TextRecognizer` に `process` が重ならない。
#[test]
fn next_process_waits_for_previous_task() {
    assert!(
        HELPER.contains("WORKER = Executors.newSingleThreadExecutor()"),
        "ワーカーが 1 本の直列でない"
    );
    assert!(
        HELPER.contains("WORKER.execute(() -> run("),
        "recognize が run をワーカーへ積んでいない"
    );
    assert!(
        run_body().contains("Tasks.await(recognizer.process("),
        "run が process の完了を待たずに戻る（次の要求の process が重なりうる）"
    );
    assert!(
        !HELPER.contains("addOnCompleteListener"),
        "完了リスナーで結果を返す形が残っている（run が完了前に戻る）"
    );
}

/// `OutOfMemoryError` を含むどの失敗でも Bitmap を 1 か所の `finally` で解放し、`finish` を try の外で 1 回だけ呼ぶ。
#[test]
fn every_failure_recycles_once_and_finishes() {
    let body = run_body();
    let process_at = body.find("recognizer.process(").expect("process を呼ぶ");
    let collect_at = body.find("collect(").expect("結果を集める");
    let oom_at = body
        .find("catch (OutOfMemoryError")
        .expect("OutOfMemoryError を捕まえる");
    assert!(
        process_at < oom_at && collect_at < oom_at,
        "process・結果の収集が OutOfMemoryError を捕まえる try の外にある"
    );
    let finally_at = body.find("} finally {").expect("finally がある");
    assert_eq!(
        body.matches(".recycle()").count(),
        1,
        "Bitmap の解放が 1 か所にまとまっていない"
    );
    let recycle_at = body.find("bmp.recycle()").expect("bmp を解放する");
    assert!(
        oom_at < finally_at && finally_at < recycle_at,
        "解放が finally の中にない"
    );
    let finishes: Vec<_> = body.match_indices("finish(id, ").map(|(i, _)| i).collect();
    let last = *finishes.last().expect("finish を呼ぶ");
    assert!(recycle_at < last, "最後の finish が後始末より前にある");
    assert!(
        finishes.iter().all(|&i| i < process_at || i == last),
        "process の後で finish を try の中から呼んでいる（失敗で呼び損ね・二重呼び出しになりうる）"
    );
}
