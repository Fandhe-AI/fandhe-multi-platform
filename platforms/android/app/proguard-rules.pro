# release の R8 の規則。目的は Log.d・Log.v の呼び出しを消すことだけ。
# GameTextInput（games-activity）が入力欄の文字列をこの 2 つで logcat へ出すため。

# JNI・Manifest・反射が名前で引くクラスとメンバーを壊さないよう、すべて名前とシグネチャごと残す。
-keep class ** { *; }
-keepattributes *
-dontobfuscate

# 依存が任意で参照するだけのクラス（端末の OS が持つ androidx.window の拡張など）が無くても止めない。
# 選ぶ機能で依存が変わり、無いクラスも変わるため一覧にしない。何も消さないので動きは変わらない。
# 抑えるのは欠けたクラスの警告だけで、規則の書き間違いなど他の警告では止まる（-ignorewarnings は使わない）。
-dontwarn **

# -keep は消さない・名前を変えないだけで、R8 は残したメソッドの本体も書き換える。
# 下の規則は呼び出し側の本体から Log.d・Log.v の呼び出しを除くので -keep と両立する
# （gallery の dex で 334 件 → 0 件、うち GameTextInput は 30 件 → 0 件。
# 残っていれば verify-android-artifacts.sh --aab が落とす）。
-assumenosideeffects class android.util.Log {
    public static int d(...);
    public static int v(...);
}
