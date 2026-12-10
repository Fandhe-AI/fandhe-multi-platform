// file-provider（iOS）の本体側。拡張 FandheFileProvider と共有する App Group のコンテナの場所を返し、
// File Provider のドメインを登録し、working set の変更を知らせる。`src/ios.rs` から C ABI で呼ばれ、
// `build.rs` が iOS でコンパイルする。約束は `src/contract.rs` の「iOS」節。
//
// 契約:
//   size_t fandhe_ios_file_provider_container(uint8_t *buf, size_t cap)
//     -> コンテナの UTF-8 のパスのバイト数（NUL を含まない）。cap を超えるときは書かずに必要なバイト数を返す。
//        0 = 使えない（FandheFileProvider.appex が同梱されていない、Info.plist の `FandheAppGroups.file-provider`
//        が無い、entitlements に無くコンテナが取れない）。どのスレッドから呼んでもよい。
//   int32_t fandhe_ios_file_provider_register(void)
//     -> 1 = ドメインがある（既にあった・足せた）。0 = 失敗・期限切れ。完了を最大 10 秒待つので main スレッドで呼ばない。
//   int32_t fandhe_ios_file_provider_signal(void)
//     -> 1 = working set への通知がエラーなしで完了した。0 = 失敗・期限切れ。待ちは register と同じ。

#import <FileProvider/FileProvider.h>
#import <Foundation/Foundation.h>
#include <string.h>

// ドメインの識別子。拡張は init(domain:) で受け取るだけで、この値を持たない。
static NSString *const kDomainId = @"file-provider";
// 完了を待つ上限。dispatch_time は単調時計。
static const int64_t kWaitNs = 10 * (int64_t)NSEC_PER_SEC;

static NSFileProviderDomain *fandhe_file_provider_domain(void) {
    NSBundle *b = NSBundle.mainBundle;
    NSString *name = [b objectForInfoDictionaryKey:@"CFBundleDisplayName"] ?: [b objectForInfoDictionaryKey:@"CFBundleName"];
    if (![name isKindOfClass:NSString.class] || name.length == 0) name = @"Fandhe";
    return [[NSFileProviderDomain alloc] initWithIdentifier:kDomainId displayName:name];
}

size_t fandhe_ios_file_provider_container(uint8_t *buf, size_t cap) {
    @autoreleasepool {
        NSURL *appex = [NSBundle.mainBundle.builtInPlugInsURL URLByAppendingPathComponent:@"FandheFileProvider.appex"];
        if (appex == nil || ![NSFileManager.defaultManager fileExistsAtPath:appex.path]) return 0;
        id groups = [NSBundle.mainBundle objectForInfoDictionaryKey:@"FandheAppGroups"];
        id gid = [groups isKindOfClass:NSDictionary.class] ? ((NSDictionary *)groups)[@"file-provider"] : nil;
        if (![gid isKindOfClass:NSString.class]) return 0;
        NSURL *root = [NSFileManager.defaultManager containerURLForSecurityApplicationGroupIdentifier:gid];
        if (root == nil) return 0;
        const char *p = root.fileSystemRepresentation;
        size_t n = p ? strlen(p) : 0;
        if (n > 0 && buf != NULL && n <= cap) memcpy(buf, p, n);
        return n;
    }
}

int32_t fandhe_ios_file_provider_register(void) {
    @autoreleasepool {
        // 期限の後に届いた完了が書くのは __block（ヒープ）の値だけで、読む側はもういない。
        dispatch_time_t deadline = dispatch_time(DISPATCH_TIME_NOW, kWaitNs);
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        __block BOOL listed = NO;
        __block BOOL found = NO;
        [NSFileProviderManager getDomainsWithCompletionHandler:^(NSArray<NSFileProviderDomain *> *domains, NSError *error) {
            listed = error == nil;
            for (NSFileProviderDomain *d in domains) {
                if ([d.identifier isEqualToString:kDomainId]) found = YES;
            }
            dispatch_semaphore_signal(sem);
        }];
        if (dispatch_semaphore_wait(sem, deadline) != 0 || !listed) return 0;
        if (found) return 1;
        __block BOOL added = NO;
        [NSFileProviderManager addDomain:fandhe_file_provider_domain()
                       completionHandler:^(NSError *error) {
                           added = error == nil;
                           dispatch_semaphore_signal(sem);
                       }];
        if (dispatch_semaphore_wait(sem, deadline) != 0) return 0;
        return added ? 1 : 0;
    }
}

int32_t fandhe_ios_file_provider_signal(void) {
    @autoreleasepool {
        NSFileProviderManager *m = [NSFileProviderManager managerForDomain:fandhe_file_provider_domain()];
        if (m == nil) return 0;
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        __block BOOL ok = NO;
        [m signalEnumeratorForContainerItemIdentifier:NSFileProviderWorkingSetContainerItemIdentifier
                                    completionHandler:^(NSError *error) {
                                        ok = error == nil;
                                        dispatch_semaphore_signal(sem);
                                    }];
        if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, kWaitNs)) != 0) return 0;
        return ok ? 1 : 0;
    }
}
