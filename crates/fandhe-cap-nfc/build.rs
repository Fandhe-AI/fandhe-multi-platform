//! iOS のときだけ `ios/fandhe_ios_nfc.m`（CoreNFC の `NFCNDEFReaderSession`）をコンパイルしてリンクする。
//! iOS 以外では何もしない。

use fandhe_platform_apple::build::{compile_objc, target_is_ios};

fn main() {
    if target_is_ios() {
        compile_objc("ios/fandhe_ios_nfc.m", &["CoreNFC", "Foundation", "UIKit"]);
    }
}
