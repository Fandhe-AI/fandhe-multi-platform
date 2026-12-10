# release の R8 の規則。目的は Log.d・Log.v の呼び出しを消すことだけ。
# GameTextInput（games-activity）が入力欄の文字列をこの 2 つで logcat へ出すため。

# JNI・Manifest・反射が名前で引くクラスとメンバーを壊さないよう、すべて名前とシグネチャごと残す。
-keep class ** { *; }
-keepattributes *
-dontobfuscate

# 依存が任意で参照するだけのクラス（端末の OS が持つ androidx.window の拡張など）が無くても止めない。
# 選ぶ機能で依存が変わり、無いクラスも変わるため一覧にしない。何も消さないので動きは変わらない。
-ignorewarnings

-assumenosideeffects class android.util.Log {
    public static int d(...);
    public static int v(...);
}
