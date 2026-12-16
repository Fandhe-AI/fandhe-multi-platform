# release の R8 の規則。使われないクラス・メソッドを消して dex を小さくし、Log.d・Log.v の呼び出しも消す。

# Rust（JNI）とネイティブ側が名前で引くクラスとメンバーは、名前とシグネチャごと残す。
# - com.fandhe.platform: 殻と機能 crate の Java（Rust が class loader で引く static メソッド・native の受け口）
# - com.google.androidgamesdk: GameActivity・GameTextInput（android-activity の C が名前で呼ぶ）
# Manifest が指すクラスは AGP が、依存の AAR が反射・JNI で使うもの（WindowInsetsCompat など）は
# その AAR の consumer rules が残す。
-keep class com.fandhe.platform.** { *; }
-keep class com.google.androidgamesdk.** { *; }
-keepattributes *
# 名前は変えない（スタックトレースと、Rust が名前で引く先の取り違えを避ける）。
-dontobfuscate

# 依存が任意で参照するだけのクラス（端末の OS が持つ androidx.window の拡張など）が無くても止めない。
# 選ぶ機能で依存が変わり、無いクラスも変わるため一覧にしない。
# 抑えるのは欠けたクラスの警告だけで、規則の書き間違いなど他の警告では止まる（-ignorewarnings は使わない）。
-dontwarn **

# GameTextInput（games-activity）が入力欄の文字列を Log.d・Log.v で logcat へ出すため、呼び出しを消す。
# 残っていれば verify-android-artifacts.sh --aab が落とす。
-assumenosideeffects class android.util.Log {
    public static int d(...);
    public static int v(...);
}
