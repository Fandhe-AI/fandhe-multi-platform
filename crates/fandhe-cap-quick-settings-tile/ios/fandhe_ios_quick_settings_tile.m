// クイック設定タイル・コントロール（iOS）の本体側。拡張 FandheCountControl と共有する App Group のコンテナのパスを返す。
// `src/ios.rs` から C ABI で呼ばれ、`build.rs` が iOS でコンパイルする。
//
// 契約:
//   size_t fandhe_ios_quick_settings_tile_dir(uint8_t *buf, size_t cap)
//     -> UTF-8 のパスのバイト数（NUL を含まない）。cap を超えるときは書かずに必要なバイト数を返す。
//        0 = 使えない（iOS 18 未満、拡張 FandheCountControl.appex が同梱されていない、Info.plist の
//        `FandheAppGroups.quick-settings` が無い、entitlements に無くコンテナが取れない）。どのスレッドから呼んでもよい。

#import <Foundation/Foundation.h>
#include <string.h>

size_t fandhe_ios_quick_settings_tile_dir(uint8_t *buf, size_t cap) {
    @autoreleasepool {
        // コントロール（ControlWidget）は iOS 18 から。拡張の無い成果物ではコントロールを置けない。どちらも 0 回と見せない。
        NSOperatingSystemVersion v18 = {18, 0, 0};
        if (![NSProcessInfo.processInfo isOperatingSystemAtLeastVersion:v18]) return 0;
        NSURL *appex = [NSBundle.mainBundle.builtInPlugInsURL URLByAppendingPathComponent:@"FandheCountControl.appex"];
        if (appex == nil || ![NSFileManager.defaultManager fileExistsAtPath:appex.path]) return 0;
        id groups = [NSBundle.mainBundle objectForInfoDictionaryKey:@"FandheAppGroups"];
        id gid = [groups isKindOfClass:NSDictionary.class] ? ((NSDictionary *)groups)[@"quick-settings"] : nil;
        if (![gid isKindOfClass:NSString.class]) return 0;
        NSURL *root = [NSFileManager.defaultManager containerURLForSecurityApplicationGroupIdentifier:gid];
        if (root == nil) return 0;
        const char *p = root.fileSystemRepresentation;
        size_t n = p ? strlen(p) : 0;
        if (n > 0 && buf != NULL && n <= cap) memcpy(buf, p, n);
        return n;
    }
}
