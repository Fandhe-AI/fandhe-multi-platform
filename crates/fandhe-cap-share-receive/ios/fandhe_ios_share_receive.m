// 共有の受け取り（iOS）の本体側。Share Extension と共有する App Group のコンテナの `share-receive/` のパスを返す。
// `src/ios.rs` から C ABI で呼ばれ、`build.rs` が iOS でコンパイルする。
//
// 契約:
//   size_t fandhe_ios_share_receive_dir(uint8_t *buf, size_t cap)
//     -> UTF-8 のパスのバイト数（NUL を含まない）。cap を超えるときは書かずに必要なバイト数を返す。
//        0 = 使えない（拡張 FandheShareExtension.appex が同梱されていない、Info.plist の
//        `FandheAppGroups.share` が無い、entitlements に無くコンテナが取れない）。どのスレッドから呼んでもよい。

#import <Foundation/Foundation.h>
#include <string.h>

size_t fandhe_ios_share_receive_dir(uint8_t *buf, size_t cap) {
    @autoreleasepool {
        // 拡張の無い成果物（実機ビルド等）では共有先に出ないため、使えると答えない。
        NSURL *appex = [NSBundle.mainBundle.builtInPlugInsURL URLByAppendingPathComponent:@"FandheShareExtension.appex"];
        if (appex == nil || ![NSFileManager.defaultManager fileExistsAtPath:appex.path]) return 0;
        id groups = [NSBundle.mainBundle objectForInfoDictionaryKey:@"FandheAppGroups"];
        id gid = [groups isKindOfClass:NSDictionary.class] ? ((NSDictionary *)groups)[@"share"] : nil;
        if (![gid isKindOfClass:NSString.class]) return 0;
        NSURL *root = [NSFileManager.defaultManager containerURLForSecurityApplicationGroupIdentifier:gid];
        if (root == nil) return 0;
        const char *p = [root URLByAppendingPathComponent:@"share-receive" isDirectory:YES].fileSystemRepresentation;
        size_t n = p ? strlen(p) : 0;
        if (n > 0 && buf != NULL && n <= cap) memcpy(buf, p, n);
        return n;
    }
}
