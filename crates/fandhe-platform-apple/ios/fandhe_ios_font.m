// OS の日本語フォントを写像して Rust（`fandhe_platform_apple::ios_japanese_font`）へ渡す（Issue #2171）。
//
// フォントの場所は OS の版で変わるため、固定のパスを持たず CoreText に聞く。W4 は、iOS のシステムフォントの
// 標準の太さ（Regular）で日本語を出すときに OS が選ぶ太さと同じ。

#import <CoreText/CoreText.h>
#import <Foundation/Foundation.h>

// 写像の先頭を返し、長さと ttc の番号を書く。見つからない・写像できないときは NULL。写像は解放しない。
const uint8_t *fandhe_ios_japanese_font(size_t *len, uint32_t *index) {
  @autoreleasepool {
    NSString *name = @"HiraginoSans-W4";
    CTFontRef font = CTFontCreateWithName((__bridge CFStringRef)name, 0, NULL);
    NSURL *url = CFBridgingRelease(CTFontCopyAttribute(font, kCTFontURLAttribute));
    CFRelease(font);
    if (url == nil) {
      return NULL;
    }
    // 無い名前には別のフォントが返るため、ファイルの中の面の名前で確かめる。並びは ttc の番号の順。
    NSArray *faces =
        CFBridgingRelease(CTFontManagerCreateFontDescriptorsFromURL((__bridge CFURLRef)url));
    uint32_t i = 0;
    for (id face in faces) {
      NSString *faceName = CFBridgingRelease(CTFontDescriptorCopyAttribute(
          (__bridge CTFontDescriptorRef)face, kCTFontNameAttribute));
      if ([faceName isEqualToString:name]) {
        break;
      }
      i++;
    }
    if (i == faces.count) {
      return NULL;
    }
    // 約 40 MB あるため、ヒープへ読まずに写像する。
    NSData *data = [NSData dataWithContentsOfURL:url
                                         options:NSDataReadingMappedAlways
                                           error:NULL];
    if (data.length == 0) {
      return NULL;
    }
    *len = data.length;
    *index = i;
    return ((__bridge NSData *)CFBridgingRetain(data)).bytes;
  }
}
