package com.fandhe.platform;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Matrix;

import com.google.android.gms.common.ConnectionResult;
import com.google.android.gms.common.GoogleApiAvailability;
import com.google.mlkit.common.MlKitException;
import com.google.mlkit.vision.common.InputImage;
import com.google.mlkit.vision.text.Text;
import com.google.mlkit.vision.text.TextRecognition;
import com.google.mlkit.vision.text.TextRecognizer;
import com.google.mlkit.vision.text.japanese.JapaneseTextRecognizerOptions;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;

// 画像の文字認識（Issue #1697、親 #1568）の Android 実装ヘルパー。設計は docs/architecture/android-image-recognition.md。
// Rust の `fandhe-cap-image-recognition/src/android.rs` が、写真選択の受け取りの中で検査を済ませた JPEG/PNG のバイト列を
// static の `recognize` へ渡し、結果を `nativeOnImageRecognitionResult` で受ける。`recognize` はワーカーへ積むだけですぐ戻る。
//
// code: 0=認識できた（lines は非 null。0 件は「文字が無い」成功）／1=非対応（GMS が SUCCESS 以外、または
// MlKitException.UNAVAILABLE）／2=失敗（復号できない・OutOfMemoryError・反転の失敗・ML Kit のそれ以外の失敗・結果や行が null）。
// 要求ごとに `nativeOnImageRecognitionResult` を 1 回だけ呼ぶ。id の照合・破棄は Rust 側（`driver::bridge`）が持つ。
//
// 向き: EXIF は Rust が読み、時計回りの回転角 `degrees` と「回転の前に左右反転するか」`mirror` を渡す（Issue #1699。
// 反転を含む EXIF 2・4・5・7 を回転だけで扱わない）。反転は Bitmap で行い、回転は `InputImage.fromBitmap` に任せる。
//
// Bitmap は ML Kit の完了（成功・失敗の両方）まで持ち、完了リスナーで recycle する。反転で作り直したときは元の Bitmap を
// すぐ recycle する。`process` の前に失敗した経路でも recycle する。画像・認識した文字・id はログへ出さない。
final class ImageRecognitionHelper {
    private static final int CODE_OK = 0;
    private static final int CODE_UNSUPPORTED = 1;
    private static final int CODE_FAILED = 2;

    // GMS 判定・復号・process・完了リスナーをすべてここで直列に回す（設計 §6）。
    private static final Executor WORKER = Executors.newSingleThreadExecutor();
    // プロセスの間 1 つだけ使い続ける（close しない。設計 §6）。WORKER の上でだけ触る。
    private static TextRecognizer recognizer;

    private ImageRecognitionHelper() {}

    private static native void nativeOnImageRecognitionResult(long requestId, int code, String[] lines);

    // Rust から JNI で呼ばれる。署名 (Landroid/content/Context;J[BIIZ)V。
    static void recognize(Context ctx, long requestId, byte[] bytes, int maxSide, int degrees, boolean mirror) {
        Context app = ctx.getApplicationContext();
        WORKER.execute(() -> run(app, requestId, bytes, maxSide, degrees, mirror));
    }

    private static void run(Context app, long id, byte[] bytes, int maxSide, int degrees, boolean mirror) {
        boolean gms;
        try {
            gms = GoogleApiAvailability.getInstance().isGooglePlayServicesAvailable(app) == ConnectionResult.SUCCESS;
        } catch (RuntimeException e) {
            // 判定できないものは使えると見なさない（ワーカーで例外を投げたままにして結果を返し損ねない）。
            gms = false;
        }
        if (!gms) {
            finish(id, CODE_UNSUPPORTED, null);
            return;
        }
        Bitmap bmp;
        try {
            bmp = decode(bytes, maxSide);
            if (bmp != null && mirror) {
                bmp = flip(bmp);
            }
        } catch (OutOfMemoryError | RuntimeException e) {
            bmp = null;
        }
        if (bmp == null) {
            finish(id, CODE_FAILED, null);
            return;
        }
        Bitmap owned = bmp;
        try {
            if (recognizer == null) {
                recognizer = TextRecognition.getClient(new JapaneseTextRecognizerOptions.Builder().build());
            }
            recognizer.process(InputImage.fromBitmap(owned, degrees))
                    .addOnCompleteListener(WORKER, task -> {
                        owned.recycle();
                        int code = CODE_FAILED;
                        String[] lines = null;
                        try {
                            if (task.isSuccessful()) {
                                lines = collect(task.getResult());
                                code = lines != null ? CODE_OK : CODE_FAILED;
                            } else {
                                Exception e = task.getException();
                                boolean unavailable = e instanceof MlKitException
                                        && ((MlKitException) e).getErrorCode() == MlKitException.UNAVAILABLE;
                                code = unavailable ? CODE_UNSUPPORTED : CODE_FAILED;
                            }
                        } catch (RuntimeException e) {
                            code = CODE_FAILED;
                            lines = null;
                        }
                        finish(id, code, lines);
                    });
        } catch (RuntimeException e) {
            owned.recycle();
            finish(id, CODE_FAILED, null);
        }
    }

    // 寸法だけ先に読み、長辺が maxSide 以下になるまで 2 の冪で間引いて復号する。復号できなければ null。
    private static Bitmap decode(byte[] bytes, int maxSide) {
        BitmapFactory.Options opts = new BitmapFactory.Options();
        opts.inJustDecodeBounds = true;
        BitmapFactory.decodeByteArray(bytes, 0, bytes.length, opts);
        int side = Math.max(opts.outWidth, opts.outHeight);
        if (side <= 0) {
            return null;
        }
        int sample = 1;
        while (side / sample > maxSide) {
            sample *= 2;
        }
        opts.inJustDecodeBounds = false;
        opts.inSampleSize = sample;
        return BitmapFactory.decodeByteArray(bytes, 0, bytes.length, opts);
    }

    // 左右反転した Bitmap を返し、元は recycle する。失敗したら元を recycle して例外をそのまま投げる。
    private static Bitmap flip(Bitmap src) {
        Matrix m = new Matrix();
        m.preScale(-1f, 1f);
        Bitmap out;
        try {
            out = Bitmap.createBitmap(src, 0, 0, src.getWidth(), src.getHeight(), m, false);
        } catch (OutOfMemoryError | RuntimeException e) {
            src.recycle();
            throw e;
        }
        if (out != src) {
            src.recycle();
        }
        return out;
    }

    // ブロック → 行の順に文字を集める。結果か行の文字が null なら null（失敗を 0 行の成功へ畳まない）。
    private static String[] collect(Text text) {
        if (text == null) {
            return null;
        }
        List<String> lines = new ArrayList<>();
        for (Text.TextBlock block : text.getTextBlocks()) {
            for (Text.Line line : block.getLines()) {
                String s = line.getText();
                if (s == null) {
                    return null;
                }
                lines.add(s);
            }
        }
        return lines.toArray(new String[0]);
    }

    private static void finish(long id, int code, String[] lines) {
        nativeOnImageRecognitionResult(id, code, lines);
    }
}
