package com.fandhe.platform;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;

import com.google.android.gms.common.ConnectionResult;
import com.google.android.gms.common.GoogleApiAvailability;
import com.google.android.gms.tasks.Tasks;
import com.google.mlkit.common.MlKitException;
import com.google.mlkit.vision.barcode.BarcodeScanner;
import com.google.mlkit.vision.barcode.BarcodeScanning;
import com.google.mlkit.vision.barcode.common.Barcode;
import com.google.mlkit.vision.common.InputImage;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;

// 画像内のバーコード・QR 読み取り（Issue #1705、親 #1570）の Android 実装ヘルパー。設計は docs/architecture/android-barcode-scan.md。
// Rust の `fandhe-cap-barcode-scan/src/android.rs` が、写真選択の受け取りの中で検査を済ませた JPEG/PNG のバイト列を
// static の `scan` へ渡し、結果を `nativeOnBarcodeScanResult` で受ける。`scan` はワーカーへ積むだけですぐ戻る。
//
// code: 0=読めた（payloads は非 null。0 件は「コードが無い」成功）／1=非対応（GMS が SUCCESS 以外、または
// MlKitException.UNAVAILABLE）／2=失敗（復号できない・OutOfMemoryError・ML Kit のそれ以外の失敗・結果の一覧が null）。
// 要求ごとに `nativeOnBarcodeScanResult` を 1 回だけ呼ぶ。id の照合・破棄は Rust 側（`driver::bridge`）が持つ。
//
// 向きは渡さない（位置枠を返さないため。設計 §2）。形式は絞らない（全形式。iOS・Web と同じ）。中身は trim しない。
//
// Bitmap は ML Kit の完了（成功・失敗の両方）まで持ち、`run` の finally の 1 か所で recycle する（OutOfMemoryError を含む
// どの失敗でも）。画像・読んだ中身・id はログへ出さない。
final class BarcodeScanHelper {
    private static final int CODE_OK = 0;
    private static final int CODE_UNSUPPORTED = 1;
    private static final int CODE_FAILED = 2;

    // GMS 判定・復号・process とその完了待ち（`Tasks.await`）をすべてここで直列に回す（設計 §7）。
    private static final Executor WORKER = Executors.newSingleThreadExecutor();
    // プロセスの間 1 つだけ使い続ける（close しない。設計 §7）。WORKER の上でだけ触る。
    private static BarcodeScanner scanner;

    private BarcodeScanHelper() {}

    private static native void nativeOnBarcodeScanResult(long requestId, int code, String[] payloads);

    // Rust から JNI で呼ばれる。署名 (Landroid/content/Context;J[BI)V。
    static void scan(Context ctx, long requestId, byte[] bytes, int maxSide) {
        Context app = ctx.getApplicationContext();
        WORKER.execute(() -> run(app, requestId, bytes, maxSide));
    }

    private static void run(Context app, long id, byte[] bytes, int maxSide) {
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
        // 復号から結果の収集までを 1 つの try に入れ、Bitmap の解放は finally の 1 か所だけで行う。
        // OutOfMemoryError を含むどの失敗でも Bitmap を解放し、finish を 1 回だけ呼ぶ（設計 §7）。
        Bitmap bmp = null;
        int code = CODE_FAILED;
        String[] payloads = null;
        try {
            bmp = decode(bytes, maxSide);
            if (bmp != null) {
                if (scanner == null) {
                    scanner = BarcodeScanning.getClient();
                }
                // 完了までこのワーカーで待つ。前の process が終わるまで次の要求を始めないため、共有の scanner に
                // process が重ならない（discard の直後に次を選んでも、前の Task の完了を待ってから始まる）。
                payloads = collect(Tasks.await(scanner.process(InputImage.fromBitmap(bmp, 0))));
                code = payloads != null ? CODE_OK : CODE_FAILED;
            }
        } catch (ExecutionException e) {
            Throwable cause = e.getCause();
            boolean unavailable = cause instanceof MlKitException
                    && ((MlKitException) cause).getErrorCode() == MlKitException.UNAVAILABLE;
            code = unavailable ? CODE_UNSUPPORTED : CODE_FAILED;
            payloads = null;
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            code = CODE_FAILED;
            payloads = null;
        } catch (OutOfMemoryError | RuntimeException e) {
            code = CODE_FAILED;
            payloads = null;
        } finally {
            if (bmp != null) {
                bmp.recycle();
            }
        }
        finish(id, code, payloads);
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

    // ML Kit の返す順に getRawValue を集める。文字列にできない値（null）は除く。一覧が null なら null（失敗を 0 件の成功へ畳まない）。
    private static String[] collect(List<Barcode> codes) {
        if (codes == null) {
            return null;
        }
        List<String> out = new ArrayList<>();
        for (Barcode code : codes) {
            String raw = code.getRawValue();
            if (raw != null) {
                out.add(raw);
            }
        }
        return out.toArray(new String[0]);
    }

    private static void finish(long id, int code, String[] payloads) {
        nativeOnBarcodeScanResult(id, code, payloads);
    }
}
