// What CoreText of this macOS does when a font lacks a character, as text for gen_tables.py.
//   clang -fobjc-arc -framework Foundation -framework CoreText coretext.m -o coretext
//   ./coretext lists FAMILIES LANG...  the default cascade of every family in a file of names, one a line, for each language
//   ./coretext virtual           what the fonts of the cascades that have no file of their own consist of
//   ./coretext families          the families an application is told of
//   ./coretext styles ROOT...     weight, width and slant of every font of the files in some folders
//   ./coretext beyond CHARS BASE WEIGHT SLANT  what draws some characters when a font of family BASE lacks them
#import <CoreText/CoreText.h>
#import <Foundation/Foundation.h>

static NSString* str(CFTypeRef x) { return (__bridge_transfer NSString*)x; }
static CTFontRef font(NSString* family, double weight) {
    NSDictionary* a = @{(id)kCTFontFamilyNameAttribute: family, (id)kCTFontTraitsAttribute: @{(id)kCTFontWeightTrait: @(weight)}};
    return CTFontCreateWithFontDescriptor(CTFontDescriptorCreateWithAttributes((__bridge CFDictionaryRef)a), 16, NULL);
}
static NSArray* cascade(CTFontRef f, NSArray* langs) {
    return (__bridge_transfer NSArray*)CTFontCopyDefaultCascadeListForLanguages(f, (__bridge CFArrayRef)langs);
}
static NSArray* system_families(void) {
    return @[@".AppleSystemUIFont", @".AppleSystemUIFontMonospaced", @".AppleSystemUIFontRounded", @".AppleSystemUIFontSerif"];
}
static NSString* family_for(CTFontRef base, unsigned c) {
    UTF32Char w = c;
    NSString* s = [[NSString alloc] initWithBytes:&w length:4 encoding:NSUTF32LittleEndianStringEncoding];
    CTFontRef g = CTFontCreateForString(base, (__bridge CFStringRef)s, CFRangeMake(0, s.length));
    NSString* r = str(CTFontCopyFamilyName(g));
    CFRelease(g);
    return r;
}
static void show(NSString* key, NSArray* cps, NSString* (^of)(unsigned)) {
    NSString* last = nil; unsigned from = 0, to = 0;
    for (NSNumber* n in cps) @autoreleasepool {
        unsigned c = n.unsignedIntValue; NSString* f = of(c);
        if (![f isEqual:last] || c != to + 1) {
            if (last) printf("%s\t%x\t%x\t%s\n", key.UTF8String, from, to, last.UTF8String);
            last = f; from = c;
        }
        to = c;
    }
    if (last) printf("%s\t%x\t%x\t%s\n", key.UTF8String, from, to, last.UTF8String);
}
int main(int argc, char** argv) {
    @autoreleasepool {
        NSString* mode = argc > 1 ? @(argv[1]) : @"";
        if ([mode isEqual:@"lists"]) {
            NSString* all = [NSString stringWithContentsOfFile:@(argv[2]) encoding:NSUTF8StringEncoding error:NULL];
            for (int l = 3; l < argc; l++) for (NSString* n in [[all componentsSeparatedByString:@"\n"] arrayByAddingObjectsFromArray:system_families()]) @autoreleasepool {
                if (!n.length) continue;
                CTFontRef f = font(n, 0);
                NSMutableArray* o = [NSMutableArray array];
                for (id x in cascade(f, @[@(argv[l])])) [o addObject:str(CTFontDescriptorCopyAttribute((__bridge CTFontDescriptorRef)x, kCTFontFamilyNameAttribute))];
                printf("%s\t%s\t%s\t%s\n", argv[l], n.UTF8String, str(CTFontCopyFamilyName(f)).UTF8String, [o componentsJoinedByString:@"|"].UTF8String);
            }
        } else if ([mode isEqual:@"virtual"]) {
            NSMutableSet* seen = [NSMutableSet set];
            for (NSString* n in [@[@"Helvetica", @"Georgia", @"Menlo", @"Papyrus"] arrayByAddingObjectsFromArray:system_families()])
                for (id x in cascade(font(n, 0), nil)) {
                    CTFontRef g = CTFontCreateWithFontDescriptor((__bridge CTFontDescriptorRef)x, 16, NULL);
                    NSString* p = str(CTFontCopyFamilyName(g));
                    if (CTFontCopyAttribute(g, kCTFontURLAttribute) || [seen containsObject:p]) continue;
                    [seen addObject:p];
                    NSCharacterSet* s = (__bridge_transfer NSCharacterSet*)CTFontCopyCharacterSet(g);
                    NSMutableArray* cps = [NSMutableArray array];
                    for (unsigned u = 0x20; u < 0x30000; u++) if ([s longCharacterIsMember:u] && (u < 0xd800 || u >= 0xe000)) [cps addObject:@(u)];
                    // Asked in the cascade of a font with hardly any characters it names the font behind it.
                    NSDictionary* a = @{(id)kCTFontNameAttribute: @"BodoniOrnamentsITCTT", (id)kCTFontCascadeListAttribute: @[x]};
                    CTFontRef bare = CTFontCreateWithFontDescriptor(CTFontDescriptorCreateWithAttributes((__bridge CFDictionaryRef)a), 16, NULL);
                    show(p, cps, ^(unsigned c) { return family_for(bare, c); });
                }
        } else if ([mode isEqual:@"families"]) {
            for (NSString* n in (__bridge_transfer NSArray*)CTFontManagerCopyAvailableFontFamilyNames()) printf("%s\n", n.UTF8String);
        } else if ([mode isEqual:@"styles"]) {
            for (int i = 2; i < argc; i++) for (NSString* p in [NSFileManager.defaultManager enumeratorAtPath:@(argv[i])]) @autoreleasepool {
                NSURL* u = [NSURL fileURLWithPath:[@(argv[i]) stringByAppendingPathComponent:p]];
                for (id x in (__bridge_transfer NSArray*)CTFontManagerCreateFontDescriptorsFromURL((__bridge CFURLRef)u)) {
                    CTFontDescriptorRef d = (__bridge CTFontDescriptorRef)x;
                    NSString* ps = str(CTFontDescriptorCopyAttribute(d, kCTFontNameAttribute));
                    // The registry of installed fonts knows better than the file, where it knows the font.
                    // It is not asked for hidden fonts, which it does not give out by name.
                    CTFontRef f = [ps hasPrefix:@"."] ? NULL : CTFontCreateWithName((__bridge CFStringRef)ps, 16, NULL);
                    BOOL same = f && [str(CTFontCopyPostScriptName(f)) isEqual:ps];
                    NSDictionary* t = (__bridge_transfer NSDictionary*)(same ? CTFontCopyTraits(f) : CTFontDescriptorCopyAttribute(d, kCTFontTraitsAttribute));
                    if (f) CFRelease(f);
                    printf("%s\t%g\t%g\t%g\n", ps.UTF8String, [t[(id)kCTFontWeightTrait] doubleValue], [t[(id)kCTFontWidthTrait] doubleValue], [t[(id)kCTFontSlantTrait] doubleValue]);
                }
            }
        } else if ([mode isEqual:@"beyond"]) {
            NSMutableArray* cps = [NSMutableArray array];
            NSString* all = [NSString stringWithContentsOfFile:@(argv[2]) encoding:NSUTF8StringEncoding error:NULL];
            for (NSString* n in [all componentsSeparatedByString:@"\n"]) if (n.length) [cps addObject:@(n.intValue)];
            NSDictionary* a = @{(id)kCTFontFamilyNameAttribute: @(argv[3]), (id)kCTFontTraitsAttribute: @{(id)kCTFontWeightTrait: @(atof(argv[4])), (id)kCTFontSymbolicTrait: @((atof(argv[4]) > 0.3 ? kCTFontTraitBold : 0) | (atoi(argv[5]) ? kCTFontTraitItalic : 0))}};
            CTFontRef f = CTFontCreateWithFontDescriptor(CTFontDescriptorCreateWithAttributes((__bridge CFDictionaryRef)a), 16, NULL);
            show(@"beyond", cps, ^(unsigned c) { return family_for(f, c); });
        }
    }
}
