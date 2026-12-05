#!/usr/bin/env bash
# デスクトップ実行体（fandhe-gallery-desktop）を最小の .app に包み、LaunchServices に登録して
# Mac で目視する（URL scheme fandhe://・ファイルの関連付け・共有の受け取り・アプリ別の言語）。
# - 理由: CFBundleURLTypes は登録済みの .app でしか効かない。`cargo fandhe gen` の macOS の Info.plist
#   （URL scheme・ファイルの関連付け・サービスメニューを含む）を .app にコピーし、LSEnvironment
#   （FANDHE_PROXY_APP=<画面>。LaunchServices 経由の起動は環境変数が渡らないため）だけを足す。
# - 出力: target/macos-url-scheme/FandheUrlScheme.app（git 管理外、ad-hoc 署名のローカル確認用）
#
# 使い方: scripts/apple/bundle-macos-url-scheme.sh [--build-only] [--screen <name>]
#   --build-only は lsregister を省く（検査用）。--screen は起動する画面（既定 url_scheme_show）。
#
# Mac 目視（括弧は人手確認の追跡先）:
# - url_scheme_show（#1212）: `open 'fandhe://hello?x=1'` で URL と受信時刻が出る（起動済み・コールドスタート）。
#   `fandhe:` や制御文字入りは「検査で弾いた件数」だけ増える。https:// 等は別 scheme のため届かない。
# - file_association_show（#414）: Finder で .txt を「このアプリケーションで開く」と名前・サイズ・先頭 16 バイトが出る。
#   x.txt というフォルダ・読み取り権限のない .txt・8 MiB 超は理由つきで開けず、.md は届かない。
# - share_receive_show（#601）: テキストエディットで文字を選び、サービス →「Fandhe で受け取る」。16 KiB 超は
#   「検査で弾いた件数」だけ増える。素の cargo run ではサービスに出ない（出ないときは再ログインか
#   `/System/Library/CoreServices/pbs -flush`）。コールドスタートで届くかは目視で確かめ、届かなければ
#   対応表の「守らない範囲」へ移す。NSServices（NSSendTypes は public.utf8-plain-text）は常に足す。
#   項目名は crates/fandhe-core/src/screens/share_receive_show.rs の SERVICE_MENU_TITLE と一致させ、
#   NSPortName は NSApp.servicesProvider のポート名と合わせるため CFBundleName を実行体名へ揃える。
# - per_app_language_show（#1054）: システム設定 → 一般 → 言語と地域 → アプリケーションで言語を変えて
#   再起動し、「言語を読む」でタグが変わるかを確かめる。
set -euo pipefail

if [ "$(uname)" != "Darwin" ]; then
  echo "macOS 専用です" >&2
  exit 1
fi

build_only=0
screen=url_scheme_show
while [ $# -gt 0 ]; do
  case "$1" in
    --build-only) build_only=1; shift ;;
    --screen)
      [ $# -ge 2 ] || { echo "使い方: $0 [--build-only] [--screen <name>]" >&2; exit 2; }
      screen="$2"; shift 2 ;;
    *) echo "使い方: $0 [--build-only] [--screen <name>]" >&2; exit 2 ;;
  esac
done
# 画面名は許可リストで照合する（plist の JSON へ未検証の文字列を入れない。A03）。
case "$screen" in
  url_scheme_show|file_association_show|share_receive_show|per_app_language_show) ;;
  *) echo "未対応の画面名です: --screen は url_scheme_show / file_association_show / share_receive_show / per_app_language_show" >&2; exit 2 ;;
esac

root="$(cd "$(dirname "$0")/../.." && pwd)"
app="$root/target/macos-url-scheme/FandheUrlScheme.app"
plist="$app/Contents/Info.plist"
exe=fandhe-gallery-desktop

(cd "$root" && cargo build -p fandhe-gallery --bin "$exe")
(cd "$root" && cargo run -q -p cargo-fandhe -- fandhe gen --manifest-path crates/fandhe-gallery/Cargo.toml)

rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$root/target/debug/$exe" "$app/Contents/MacOS/$exe"
cp "$root/crates/fandhe-gallery/gen/macos/Info.plist" "$plist"
# $screen は上の許可リストを通った固定の識別子だけ。
plutil -insert LSEnvironment -json "{\"FANDHE_PROXY_APP\":\"$screen\"}" "$plist"
plutil -lint "$plist"

codesign --force --sign - "$app"

if [ "$build_only" -eq 0 ]; then
  lsregister=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
  "$lsregister" -f "$app"
fi

echo "作成: $app"
