// Flat C ABI over Skia m157 + HarfBuzz for the Blood package `sk`.
//
// Ownership has two kinds of handle:
//   counted  Image, Picture, Surface, Context, Recorder, Pdf: released by the caller.
//   pooled   Path, Shader, Filter, ColorFilter: freed by nk_pool_end, so painting code never frees.
// Typefaces are interned for the life of the process.

#include <cstdlib>
#include <thread>
#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <map>
#include <memory>
#include <mutex>
#include <thread>
#include <optional>
#include <string>
#include <atomic>
#include <unordered_map>
#include <vector>

#include <sys/mman.h>
#ifdef __APPLE__
#include <sys/sysctl.h>
#else
#include <unistd.h>
#endif
#if defined(__APPLE__)
#include <malloc/malloc.h>
#elif defined(__GLIBC__)
#include <malloc.h>
#endif
#include "include/codec/SkCodec.h"
#include "include/codec/SkPixmapUtils.h"
#include "include/core/SkAnnotation.h"
#include "include/core/SkBitmap.h"
#include "include/core/SkBlurTypes.h"
#include "include/core/SkCanvas.h"
#include "include/core/SkColorFilter.h"
#include "include/core/SkColorSpace.h"
#include "include/core/SkContourMeasure.h"
#include "include/core/SkData.h"
#include "include/core/SkFont.h"
#include "include/core/SkFontArguments.h"
#include "include/core/SkFontMetrics.h"
#include "include/core/SkFontMgr.h"
#include "include/core/SkFontParameters.h"
#include "include/core/SkGraphics.h"
#include "include/core/SkImage.h"
#include "include/core/SkImageFilter.h"
#include "include/core/SkImageGenerator.h"
#include "include/core/SkMaskFilter.h"
#include "include/core/SkPath.h"
#include "include/core/SkPathBuilder.h"
#include "include/core/SkPathEffect.h"
#include "include/core/SkPathUtils.h"
#include "include/core/SkPicture.h"
#include "include/core/SkPictureRecorder.h"
#include "include/core/SkPixmap.h"
#include "include/core/SkRRect.h"
#include "include/core/SkShader.h"
#include "include/core/SkStream.h"
#include "include/core/SkSurface.h"
#include "include/core/SkTypeface.h"
#include "include/docs/SkPDFDocument.h"
#include "include/docs/SkPDFJpegHelpers.h"
#include "include/effects/SkDashPathEffect.h"
#include "include/effects/SkGradient.h"
#include "include/effects/SkImageFilters.h"
#include "include/effects/SkLumaColorFilter.h"
#include "include/effects/SkPerlinNoiseShader.h"
#include "include/encode/SkJpegEncoder.h"
#include "include/encode/SkPngEncoder.h"
#include "include/pathops/SkPathOps.h"
#include "include/core/SkRegion.h"
#include "include/utils/SkNoDrawCanvas.h"
#include "include/utils/SkParsePath.h"
#include "src/core/SkAdvancedTypefaceMetrics.h"
#include "src/core/SkAnnotationKeys.h"
#include "src/core/SkColorSpacePriv.h"
#include "src/core/SkDescriptor.h"
#include "src/core/SkMaskFilterBase.h"
#include "src/core/SkPathEffectBase.h"
#include "src/core/SkScalerContext.h"
#include "src/core/SkTextBlobPriv.h"
#include "src/shaders/SkImageShader.h"
#include "src/shaders/SkLocalMatrixShader.h"
#include "src/shaders/SkPictureShader.h"
#include "src/shaders/SkShaderBase.h"
#include "src/shaders/gradients/SkGradientBaseShader.h"
#include "modules/skunicode/include/SkUnicode.h"
#include "modules/skunicode/include/SkUnicode_icu.h"

#include "hb.h"
#include "hb-ot.h"

#ifdef __APPLE__
#include "include/gpu/ganesh/GrBackendSurface.h"
#include "include/gpu/ganesh/GrDirectContext.h"
#include "include/gpu/ganesh/SkImageGanesh.h"
#include "include/gpu/ganesh/SkSurfaceGanesh.h"
#include "include/gpu/ganesh/mtl/GrMtlBackendContext.h"
#include "include/gpu/ganesh/mtl/GrMtlBackendSurface.h"
#include "include/gpu/ganesh/mtl/GrMtlDirectContext.h"
#include "include/gpu/ganesh/mtl/GrMtlTypes.h"
#include "include/ports/SkFontMgr_mac_ct.h"
#include "include/ports/SkTypeface_mac.h"
#else
#include "include/ports/SkFontMgr_fontconfig.h"
#include "include/ports/SkFontScanner_FreeType.h"
#endif

#define NK extern "C" __attribute__((visibility("default")))

// A typeface whose glyph masks skip Skia's contrast and gamma curve. Chrome builds Skia without
// SK_GAMMA_APPLY_TO_A8, so its plain grey text has no curve; this library is built with it.
// Skia declares the names of both classes as friends, which is what makes forwarding possible.
class SkTypeface_proxy : public SkTypeface {
public:
    explicit SkTypeface_proxy(sk_sp<SkTypeface> tf)
        : SkTypeface(tf->fontStyle(), tf->isFixedPitch()), real(std::move(tf)) {}

protected:
    void onFilterRec(SkScalerContextRec* rec) const override {
        real->onFilterRec(rec);
        rec->ignorePreBlend();
    }
    std::unique_ptr<SkScalerContext> onCreateScalerContext(const SkScalerContextEffects&, const SkDescriptor*) const override;

    int onGetUPEM() const override { return real->getUnitsPerEm(); }
    std::unique_ptr<SkStreamAsset> onOpenStream(int* i) const override { return real->onOpenStream(i); }
    sk_sp<SkTypeface> onMakeClone(const SkFontArguments& a) const override { return real->onMakeClone(a); }
    bool onGlyphMaskNeedsCurrentColor() const override { return real->glyphMaskNeedsCurrentColor(); }
    int onGetVariationDesignPosition(SkSpan<SkFontArguments::VariationPosition::Coordinate> c) const override {
        return real->onGetVariationDesignPosition(c);
    }
    int onGetVariationDesignParameters(SkSpan<SkFontParameters::Variation::Axis> a) const override {
        return real->onGetVariationDesignParameters(a);
    }
    SkFontStyle onGetFontStyle() const override { return real->onGetFontStyle(); }
    bool onGetFixedPitch() const override { return real->onGetFixedPitch(); }
    void onGetFamilyName(SkString* n) const override { real->onGetFamilyName(n); }
    bool onGetPostScriptName(SkString* n) const override { return real->getPostScriptName(n); }
    int onGetResourceName(SkString* n) const override { return real->getResourceName(n); }
    LocalizedStrings* onCreateFamilyNameIterator() const override { return real->createFamilyNameIterator(); }
    int onGetTableTags(SkSpan<SkFontTableTag> t) const override { return real->readTableTags(t); }
    size_t onGetTableData(SkFontTableTag t, size_t at, size_t n, void* out) const override {
        return real->getTableData(t, at, n, out);
    }
    void onGetFontDescriptor(SkFontDescriptor* d, bool* local) const override { real->onGetFontDescriptor(d, local); }
    void getGlyphToUnicodeMap(SkSpan<SkUnichar> m) const override { real->getGlyphToUnicodeMap(m); }
    void getPostScriptGlyphNames(SkString* n) const override { real->getPostScriptGlyphNames(n); }
    std::unique_ptr<SkAdvancedTypefaceMetrics> onGetAdvancedMetrics() const override { return real->onGetAdvancedMetrics(); }
    void onCharsToGlyphs(SkSpan<const SkUnichar> c, SkSpan<SkGlyphID> g) const override { real->unicharsToGlyphs(c, g); }
    int onCountGlyphs() const override { return real->countGlyphs(); }
    void* onGetCTFontRef() const override { return real->onGetCTFontRef(); }
    bool onGetKerningPairAdjustments(SkSpan<const SkGlyphID> g, SkSpan<int32_t> a) const override {
        return real->onGetKerningPairAdjustments(g, a);
    }

private:
    sk_sp<SkTypeface> real;
};

class SkScalerContext_proxy : public SkScalerContext {
public:
    SkScalerContext_proxy(std::unique_ptr<SkScalerContext> c, SkTypeface& tf, const SkScalerContextEffects& fx,
                          const SkDescriptor* d)
        : SkScalerContext(tf, fx, d), real(std::move(c)) {}

protected:
    GlyphMetrics generateMetrics(const SkGlyph& g, SkArenaAlloc* a) override { return real->generateMetrics(g, a); }
    void generateImage(const SkGlyph& g, void* out) override { real->generateImage(g, out); }
    std::optional<GeneratedPath> generatePath(const SkGlyph& g) override { return real->generatePath(g); }
    sk_sp<SkDrawable> generateDrawable(const SkGlyph& g) override { return real->generateDrawable(g); }
    void generateFontMetrics(SkFontMetrics* m) override { real->generateFontMetrics(m); }

private:
    std::unique_ptr<SkScalerContext> real;
};

std::unique_ptr<SkScalerContext> SkTypeface_proxy::onCreateScalerContext(const SkScalerContextEffects& fx,
                                                                         const SkDescriptor* d) const {
    // The real context filters the record again by its own rules, so it gets one without the curve.
    SkAutoDescriptor flat(*d);
    const void* rec = flat.getDesc()->findEntry(kRec_SkDescriptorTag, nullptr);
    static_cast<SkScalerContextRec*>(const_cast<void*>(rec))->ignorePreBlend();
    return std::make_unique<SkScalerContext_proxy>(real->onCreateScalerContext(fx, flat.getDesc()),
                                                   *const_cast<SkTypeface_proxy*>(this), fx, d);
}

namespace {

struct Path {
    SkPathBuilder b;
};

struct Pool {
    std::vector<std::unique_ptr<Path>> paths;
    std::vector<sk_sp<SkRefCnt>> refs;
    std::vector<sk_sp<SkFlattenable>> flats;
};

Pool& pool() {
    thread_local Pool p;
    return p;
}

template <typename T> T* keep(sk_sp<T> p) {
    T* raw = p.get();
    if (raw) pool().flats.push_back(std::move(p));
    return raw;
}

sk_sp<SkFontMgr>& mgr() {
    // Never freed: `nk_warm` may still be at work when the program ends.
    static auto* m = new sk_sp<SkFontMgr>([] {
#ifdef __APPLE__
        return SkFontMgr_New_CoreText(nullptr);
#else
        return SkFontMgr_New_FontConfig(nullptr, SkFontScanner_Make_FreeType());
#endif
    }());
    return *m;
}

sk_sp<SkUnicode>& unicode() {
    static sk_sp<SkUnicode> u = SkUnicodes::ICU::Make();
    return u;
}

struct Later {
    std::string path, name;
    int index = 0;
    const uint8_t* bytes = nullptr;
    size_t size = 0;
    std::vector<SkFontArguments::VariationPosition::Coordinate> place;
    sk_sp<SkTypeface> make() const;
};

struct Face {
    uint32_t id = 0;
    std::unique_ptr<Later> later;
    std::once_flag made;
    sk_sp<SkTypeface> own;
    const sk_sp<SkTypeface>& tf();
    int upem() { return tf()->getUnitsPerEm(); }
    std::once_flag plain_once;
    sk_sp<SkTypeface> plain;  // tf without the curve
    std::once_flag hb_once;
    hb_font_t* hb = nullptr;
};

std::mutex face_mutex;
std::map<uint32_t, std::unique_ptr<Face>>& faces() {
    static auto* m = new std::map<uint32_t, std::unique_ptr<Face>>();
    return *m;
}

// Skia's number of a face made later -> that face.
std::map<uint32_t, Face*>& made_later() {
    static auto* m = new std::map<uint32_t, Face*>();
    return *m;
}

sk_sp<SkTypeface> Later::make() const {
    sk_sp<SkTypeface> tf;
    if (bytes) {
        tf = mgr()->makeFromData(SkData::MakeWithoutCopy(bytes, size), index);
    } else {
#ifdef __APPLE__
        // The system's own way to a font in a file: opened from its bytes alone, Skia takes only the first font
        // of a collection and draws emoji otherwise.
        CFURLRef url = CFURLCreateFromFileSystemRepresentation(nullptr, reinterpret_cast<const UInt8*>(path.data()), static_cast<CFIndex>(path.size()), false);
        CFStringRef want = CFStringCreateWithBytes(nullptr, reinterpret_cast<const UInt8*>(name.data()), static_cast<CFIndex>(name.size()), kCFStringEncodingUTF8, false);
        // The system's font for interfaces has hundreds of named styles, and listing them takes 5 ms.
        if (want && name == ".SFNS-Regular") {
            CTFontRef f = CTFontCreateUIFontForLanguage(kCTFontUIFontSystem, 0, nullptr);
            CFStringRef n = f ? CTFontCopyPostScriptName(f) : nullptr;
            if (n && CFStringCompare(n, want, 0) == kCFCompareEqualTo) tf = SkMakeTypefaceFromCTFont(f);
            if (n) CFRelease(n);
            if (f) CFRelease(f);
        }
        CFArrayRef all = url && !tf ? CTFontManagerCreateFontDescriptorsFromURL(url) : nullptr;
        CTFontDescriptorRef found = nullptr;
        for (CFIndex i = 0; all && want && !found && i < CFArrayGetCount(all); i++) {
            auto d = static_cast<CTFontDescriptorRef>(CFArrayGetValueAtIndex(all, i));
            auto n = static_cast<CFStringRef>(CTFontDescriptorCopyAttribute(d, kCTFontNameAttribute));
            if (n && CFStringCompare(n, want, kCFCompareCaseInsensitive) == kCFCompareEqualTo) found = d;
            if (n) CFRelease(n);
        }
        if (!found && all && index < CFArrayGetCount(all)) found = static_cast<CTFontDescriptorRef>(CFArrayGetValueAtIndex(all, index));
        if (found) {
            // Emoji grow and move at small sizes only where the system was asked for them by name.
            CTFontRef f = name == "AppleColorEmoji" ? CTFontCreateWithName(want, 0, nullptr) : CTFontCreateWithFontDescriptor(found, 0, nullptr);
            tf = SkMakeTypefaceFromCTFont(f);
            CFRelease(f);
        }
        if (all) CFRelease(all);
        if (want) CFRelease(want);
        if (url) CFRelease(url);
#else
        tf = mgr()->makeFromFile(path.c_str(), index);
#endif
    }
    if (tf && !place.empty()) {
        SkFontArguments args;
        args.setVariationDesignPosition({place.data(), static_cast<int>(place.size())});
        if (auto moved = tf->makeClone(args)) tf = std::move(moved);
    }
    return tf ? tf : SkTypeface::MakeEmpty();
}

const sk_sp<SkTypeface>& Face::tf() {
    if (later) std::call_once(made, [this] {
        own = later->make();
        std::lock_guard<std::mutex> lock(face_mutex);
        made_later()[own->uniqueID()] = this;
    });
    return own;
}

Face* intern(sk_sp<SkTypeface> tf) {
    if (!tf) return nullptr;
    std::lock_guard<std::mutex> lock(face_mutex);
    auto known = made_later().find(tf->uniqueID());
    if (known != made_later().end()) return known->second;
    auto& slot = faces()[tf->uniqueID()];
    if (!slot) {
        slot = std::make_unique<Face>();
        slot->id = tf->uniqueID();
        slot->own = std::move(tf);
    }
    return slot.get();
}

Face* face_numbered(uint32_t id) {
    std::lock_guard<std::mutex> lock(face_mutex);
    auto at = faces().find(id);
    return at == faces().end() ? nullptr : at->second.get();
}

hb_blob_t* table_blob(hb_face_t*, hb_tag_t tag, void* user) {
    auto* tf = static_cast<SkTypeface*>(user);
    sk_sp<SkData> d = tf->copyTableData(tag);
    if (!d) return nullptr;
    SkData* raw = d.release();
    return hb_blob_create(static_cast<const char*>(raw->data()), raw->size(), HB_MEMORY_MODE_READONLY, raw,
                          [](void* p) { static_cast<SkData*>(p)->unref(); });
}

hb_font_t* hb_of(Face* f) {
    std::call_once(f->hb_once, [f] {
        hb_face_t* face = hb_face_create_for_tables(table_blob, f->tf().get(), nullptr);
        hb_face_set_upem(face, f->upem());
        hb_font_t* font = hb_font_create(face);
        hb_face_destroy(face);
        hb_font_set_scale(font, f->upem() * 64, f->upem() * 64);
        hb_ot_font_set_funcs(font);
        int n = f->tf()->getVariationDesignPosition({});
        if (n > 0) {
            std::vector<SkFontArguments::VariationPosition::Coordinate> c(n);
            n = f->tf()->getVariationDesignPosition({c.data(), c.size()});
            std::vector<hb_variation_t> v;
            for (int i = 0; i < n; i++) v.push_back({c[i].axis, c[i].value});
            hb_font_set_variations(font, v.data(), v.size());
        }
        hb_font_make_immutable(font);
        f->hb = font;
    });
    return f->hb;
}

const sk_sp<SkTypeface>& plain_of(Face* f) {
    std::call_once(f->plain_once, [f] { f->plain = sk_make_sp<SkTypeface_proxy>(f->tf()); });
    return f->plain;
}

sk_sp<SkData> take(const uint8_t* p, size_t n) { return SkData::MakeWithCopy(p, n); }

SkM44 m6(const float* m) {
    return SkM44(m[0], m[2], 0, m[4], m[1], m[3], 0, m[5], 0, 0, 1, 0, 0, 0, 0, 1);
}
SkMatrix mx(const float* m) { return SkMatrix::MakeAll(m[0], m[2], m[4], m[1], m[3], m[5], 0, 0, 1); }

SkRRect rr(const float* r) {
    SkRRect out;
    SkVector v[4] = {{r[4], r[5]}, {r[6], r[7]}, {r[8], r[9]}, {r[10], r[11]}};
    out.setRectRadii(SkRect::MakeXYWH(r[0], r[1], r[2], r[3]), v);
    return out;
}

SkRect xywh(const float* r) { return SkRect::MakeXYWH(r[0], r[1], r[2], r[3]); }

SkSurfaceProps props(float contrast, float gamma) {
    SkSurfaceProps d;
    if (contrast < 0) return d;
    return SkSurfaceProps(d.flags(), d.pixelGeometry(), contrast, gamma);
}

std::vector<uint8_t>& out_bytes() {
    thread_local std::vector<uint8_t> b;
    return b;
}
int64_t give(const void* p, size_t n) {
    auto& b = out_bytes();
    b.assign(static_cast<const uint8_t*>(p), static_cast<const uint8_t*>(p) + n);
    return static_cast<int64_t>(n);
}
int64_t give(const SkData* d) { return d ? give(d->data(), d->size()) : -1; }

}  // namespace

struct NkPaint {
    float r, g, b, a;
    int32_t style;  // 0 fill, 1 stroke, 2 both
    float width, miter;
    int32_t cap, join;   // butt round square; miter round bevel
    int32_t blend;       // SkBlendMode
    int32_t aa;
    float blur;          // mask blur sigma; 0 = none
    float dash_on, dash_off, dash_phase;  // simple dash; both 0 = solid
    int32_t dither;
    uint64_t shader, filter, color_filter, dash;
};

struct NkFont {
    uint64_t face;
    float size, scale_x, skew_x;
    int32_t edging;   // 0 alias, 1 gray, 2 subpixel
    int32_t hinting;  // 0 none, 1 slight, 2 normal, 3 full
    int32_t subpixel, linear, embolden, baseline_snap;
    int32_t no_curve;
};

static SkPaint to_paint(const NkPaint* p) {
    SkPaint o;
    o.setColor4f({p->r, p->g, p->b, p->a}, nullptr);
    o.setAntiAlias(p->aa != 0);
    o.setDither(p->dither != 0);
    o.setStyle(p->style == 0   ? SkPaint::kFill_Style
               : p->style == 1 ? SkPaint::kStroke_Style
                               : SkPaint::kStrokeAndFill_Style);
    if (p->style != 0) {
        o.setStrokeWidth(p->width);
        o.setStrokeMiter(p->miter);
        o.setStrokeCap(static_cast<SkPaint::Cap>(p->cap));
        o.setStrokeJoin(static_cast<SkPaint::Join>(p->join));
    }
    o.setBlendMode(static_cast<SkBlendMode>(p->blend));
    if (p->blur > 0) o.setMaskFilter(SkMaskFilter::MakeBlur(kNormal_SkBlurStyle, p->blur, true));
    if (p->dash_on > 0 || p->dash_off > 0) {
        float d[2] = {p->dash_on, p->dash_off};
        o.setPathEffect(SkDashPathEffect::Make({d, 2}, p->dash_phase));
    }
    if (p->dash) o.setPathEffect(sk_ref_sp(reinterpret_cast<SkPathEffect*>(p->dash)));
    if (p->shader) o.setShader(sk_ref_sp(reinterpret_cast<SkShader*>(p->shader)));
    if (p->filter) o.setImageFilter(sk_ref_sp(reinterpret_cast<SkImageFilter*>(p->filter)));
    if (p->color_filter) o.setColorFilter(sk_ref_sp(reinterpret_cast<SkColorFilter*>(p->color_filter)));
    return o;
}

static SkFont to_font(const NkFont* f) {
    auto* face = reinterpret_cast<Face*>(f->face);
    SkFont o(!face ? nullptr : f->no_curve ? plain_of(face) : face->tf(), f->size, f->scale_x, f->skew_x);
    o.setEdging(static_cast<SkFont::Edging>(f->edging));
    o.setHinting(static_cast<SkFontHinting>(f->hinting));
    o.setSubpixel(f->subpixel != 0);
    o.setLinearMetrics(f->linear != 0);
    o.setEmbolden(f->embolden != 0);
    o.setBaselineSnap(f->baseline_snap != 0);
    return o;
}

static SkSamplingOptions sampling(int32_t s) {
    switch (s) {
        case 0: return SkSamplingOptions(SkFilterMode::kNearest);
        case 1: return SkSamplingOptions(SkFilterMode::kLinear);
        case 2: return SkSamplingOptions(SkFilterMode::kLinear, SkMipmapMode::kLinear);
        case 4: return SkSamplingOptions(SkFilterMode::kLinear, SkMipmapMode::kNearest);
        default: return SkSamplingOptions(SkCubicResampler::Mitchell());
    }
}

// ---- pool

NK uint64_t nk_pool_begin() {
    auto& p = pool();
    return (static_cast<uint64_t>(p.paths.size()) << 32) | p.flats.size();
}
NK void nk_pool_end(uint64_t mark) {
    auto& p = pool();
    size_t paths = mark >> 32, flats = mark & 0xffffffffu;
    if (p.paths.size() > paths) p.paths.resize(paths);
    if (p.flats.size() > flats) p.flats.resize(flats);
}

// The bytes the last call of this thread produced (PNG, PDF, a font table, a name).
NK void nk_take_bytes(uint8_t* out, size_t n) {
    auto& b = out_bytes();
    memcpy(out, b.data(), std::min(n, b.size()));
    std::vector<uint8_t>().swap(b);
}
NK void nk_take_u32(uint32_t* out, size_t n) { nk_take_bytes(reinterpret_cast<uint8_t*>(out), n * 4); }
NK void nk_take_f32(float* out, size_t n) { nk_take_bytes(reinterpret_cast<uint8_t*>(out), n * 4); }

// ---- surfaces and canvas

NK SkSurface* nk_surface_raster(int32_t w, int32_t h, float contrast, float gamma) {
    SkSurfaceProps p = props(contrast, gamma);
    return SkSurfaces::Raster(SkImageInfo::MakeN32Premul(w, h), &p).release();
}
// The same, on pages of its own that go back to the system with the surface. The allocator would
// keep them: macOS holds on to dozens of large blocks for as long as the process lives.
NK SkSurface* nk_surface_mapped(int32_t w, int32_t h, float contrast, float gamma) {
    SkSurfaceProps p = props(contrast, gamma);
    SkImageInfo info = SkImageInfo::MakeN32Premul(w, h);
    size_t n = info.computeMinByteSize();
    if (w <= 0 || h <= 0 || n > INT32_MAX) return nullptr;
    void* at = mmap(nullptr, n, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (at == MAP_FAILED) return nullptr;
    auto unmap = [](void* pixels, void* size) { munmap(pixels, reinterpret_cast<size_t>(size)); };
    return SkSurfaces::WrapPixels(info, at, info.minRowBytes(), unmap, reinterpret_cast<void*>(n), &p).release();
}
NK void nk_surface_free(SkSurface* s) { SkSafeUnref(s); }
NK SkCanvas* nk_surface_canvas(SkSurface* s) { return s->getCanvas(); }
NK SkImage* nk_surface_snapshot(SkSurface* s) { return s->makeImageSnapshot().release(); }
NK int32_t nk_surface_read(SkSurface* s, int32_t x, int32_t y, int32_t w, int32_t h, uint8_t* out, size_t n) {
    if (n < static_cast<size_t>(w) * h * 4) return 0;
    auto info = SkImageInfo::Make(w, h, kRGBA_8888_SkColorType, kUnpremul_SkAlphaType);
    return s->readPixels(info, out, w * 4, x, y);
}
// As the GPU has them: blue, green, red, alpha, premultiplied.
NK int32_t nk_surface_bgra(SkSurface* s, int32_t x, int32_t y, int32_t w, int32_t h, uint8_t* out, size_t n) {
    if (n < static_cast<size_t>(w) * h * 4) return 0;
    return s->readPixels(SkImageInfo::Make(w, h, kBGRA_8888_SkColorType, kPremul_SkAlphaType), out, w * 4, x, y);
}

NK int32_t nk_save(SkCanvas* c) { return c->save(); }
NK void nk_restore(SkCanvas* c) { c->restore(); }
NK void nk_restore_to(SkCanvas* c, int32_t n) { c->restoreToCount(n); }
NK int32_t nk_save_count(SkCanvas* c) { return c->getSaveCount(); }
NK void nk_translate(SkCanvas* c, float x, float y) { c->translate(x, y); }
NK void nk_scale(SkCanvas* c, float x, float y) { c->scale(x, y); }
NK void nk_rotate(SkCanvas* c, float deg) { c->rotate(deg); }
NK void nk_concat(SkCanvas* c, const float* m, size_t) { c->concat(m6(m)); }
// Row major 3x3: may carry perspective.
NK void nk_concat9(SkCanvas* c, const float* m, size_t) {
    c->concat(SkMatrix::MakeAll(m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7], m[8]));
}
NK void nk_set_matrix(SkCanvas* c, const float* m, size_t) { c->setMatrix(m6(m)); }
NK void nk_get_matrix(SkCanvas* c, float* o, size_t) {
    SkMatrix m = c->getTotalMatrix();
    o[0] = m.getScaleX(); o[1] = m.getSkewY(); o[2] = m.getSkewX();
    o[3] = m.getScaleY(); o[4] = m.getTranslateX(); o[5] = m.getTranslateY();
}
NK int32_t nk_clip_bounds(SkCanvas* c, float* o, size_t) {
    SkRect r;
    bool any = c->getLocalClipBounds(&r);
    o[0] = r.x(); o[1] = r.y(); o[2] = r.width(); o[3] = r.height();
    return any;
}
NK void nk_clear(SkCanvas* c, float r, float g, float b, float a) { c->clear(SkColor4f{r, g, b, a}); }
NK void nk_clip_rect(SkCanvas* c, float x, float y, float w, float h, int32_t diff, int32_t aa) {
    c->clipRect(SkRect::MakeXYWH(x, y, w, h), diff ? SkClipOp::kDifference : SkClipOp::kIntersect, aa != 0);
}
NK void nk_clip_rrect(SkCanvas* c, const float* r, size_t, int32_t diff, int32_t aa) {
    c->clipRRect(rr(r), diff ? SkClipOp::kDifference : SkClipOp::kIntersect, aa != 0);
}
NK void nk_clip_path(SkCanvas* c, Path* p, int32_t diff, int32_t aa) {
    c->clipPath(p->b.snapshot(), diff ? SkClipOp::kDifference : SkClipOp::kIntersect, aa != 0);
}
NK void nk_save_layer(SkCanvas* c, const float* bounds, size_t nb, const NkPaint* p, SkImageFilter* backdrop) {
    SkRect r;
    if (nb >= 4) r = xywh(bounds);
    SkPaint paint = to_paint(p);
    c->saveLayer(SkCanvas::SaveLayerRec(nb >= 4 ? &r : nullptr, &paint, backdrop, 0));
}

NK void nk_draw_paint(SkCanvas* c, const NkPaint* p) { c->drawPaint(to_paint(p)); }
NK void nk_draw_rect(SkCanvas* c, float x, float y, float w, float h, const NkPaint* p) {
    c->drawRect(SkRect::MakeXYWH(x, y, w, h), to_paint(p));
}
// By its edges, which width and height would round: 0 draws a rect, 1 an oval, 2 clips to it, 3 cuts it out.
NK void nk_box(SkCanvas* c, int32_t what, float l, float t, float r, float b, const NkPaint* p) {
    SkRect q = SkRect::MakeLTRB(l, t, r, b);
    if (what == 0) c->drawRect(q, to_paint(p));
    else if (what == 1) c->drawOval(q, to_paint(p));
    else c->clipRect(q, what == 3 ? SkClipOp::kDifference : SkClipOp::kIntersect, true);
}
NK void nk_draw_rrect(SkCanvas* c, const float* r, size_t, const NkPaint* p) { c->drawRRect(rr(r), to_paint(p)); }
NK void nk_draw_drrect(SkCanvas* c, const float* o, size_t, const float* i, size_t, const NkPaint* p) {
    c->drawDRRect(rr(o), rr(i), to_paint(p));
}
NK void nk_draw_oval(SkCanvas* c, float x, float y, float w, float h, const NkPaint* p) {
    c->drawOval(SkRect::MakeXYWH(x, y, w, h), to_paint(p));
}
NK void nk_draw_circle(SkCanvas* c, float x, float y, float r, const NkPaint* p) { c->drawCircle(x, y, r, to_paint(p)); }
NK void nk_draw_line(SkCanvas* c, float x0, float y0, float x1, float y1, const NkPaint* p) {
    c->drawLine(x0, y0, x1, y1, to_paint(p));
}
NK void nk_draw_points(SkCanvas* c, const float* xy, size_t n, const NkPaint* p) {
    c->drawPoints(SkCanvas::kPoints_PointMode, {reinterpret_cast<const SkPoint*>(xy), n / 2}, to_paint(p));
}
NK void nk_draw_path(SkCanvas* c, Path* p, const NkPaint* paint) { c->drawPath(p->b.snapshot(), to_paint(paint)); }
NK void nk_draw_picture(SkCanvas* c, SkPicture* p) { c->drawPicture(p); }
NK void nk_draw_image(SkCanvas* c, SkImage* img, const float* src, size_t, const float* dst, size_t, int32_t s,
                      int32_t strict, const NkPaint* p) {
    SkPaint paint = to_paint(p);
    c->drawImageRect(img, xywh(src), xywh(dst), sampling(s), &paint,
                     strict ? SkCanvas::kStrict_SrcRectConstraint : SkCanvas::kFast_SrcRectConstraint);
}
NK void nk_draw_image_nine(SkCanvas* c, SkImage* img, int32_t l, int32_t t, int32_t r, int32_t b, const float* dst,
                           size_t, const NkPaint* p) {
    SkPaint paint = to_paint(p);
    c->drawImageNine(img, SkIRect::MakeLTRB(l, t, r, b), xywh(dst), SkFilterMode::kLinear, &paint);
}
NK void nk_annotate_url(SkCanvas* c, float x, float y, float w, float h, const char* url, size_t n) {
    auto d = SkData::MakeWithCString(std::string(url, n).c_str());
    SkAnnotateRectWithURL(c, SkRect::MakeXYWH(x, y, w, h), d.get());
}

// ---- pictures

NK SkPictureRecorder* nk_recorder_new() { return new SkPictureRecorder(); }
NK SkCanvas* nk_recorder_begin(SkPictureRecorder* r, float x, float y, float w, float h) {
    return r->beginRecording(SkRect::MakeXYWH(x, y, w, h));
}
NK SkPicture* nk_recorder_finish(SkPictureRecorder* r) {
    SkPicture* p = r->finishRecordingAsPicture().release();
    delete r;
    return p;
}
NK void nk_picture_retain(SkPicture* p) { SkSafeRef(p); }
NK void nk_picture_free(SkPicture* p) { SkSafeUnref(p); }
NK uint32_t nk_picture_id(SkPicture* p) { return p->uniqueID(); }
NK uint64_t nk_picture_bytes(SkPicture* p) { return p->approximateBytesUsed(); }
NK int32_t nk_picture_ops(SkPicture* p) { return p->approximateOpCount(true); }

// ---- images

NK SkImage* nk_image_rgba(int32_t w, int32_t h, int32_t premul, const uint8_t* px, size_t n) {
    if (w <= 0 || h <= 0 || n < static_cast<size_t>(w) * h * 4) return nullptr;
    auto info = SkImageInfo::Make(w, h, kRGBA_8888_SkColorType, premul ? kPremul_SkAlphaType : kUnpremul_SkAlphaType,
                                  SkColorSpace::MakeSRGB());
    return SkImages::RasterFromData(info, take(px, n), w * 4).release();
}
// Keeps the encoded bytes, so a JPEG goes into a PDF as it is.
NK SkImage* nk_image_encoded(const uint8_t* p, size_t n) {
    return SkImages::DeferredFromEncodedData(take(p, n)).release();
}
// Bytes of unpacked pictures that are kept, and as many as may be when one page needs more than that.
constexpr size_t UNPACKED = 256 << 20, UNPACKED_MOST = 512 << 20;
// A picture in the file it came in, unpacked when it is drawn: only a few stay unpacked at a time.
// Skia calls a generator for one thread at a time. Again so soon: the page has more than there is room for.
void note_unpacking(std::chrono::steady_clock::time_point& last) {
    auto now = std::chrono::steady_clock::now();
    if (last.time_since_epoch().count() && now - last < std::chrono::seconds(2)) SkGraphics::SetResourceCacheTotalByteLimit(UNPACKED_MOST);
    last = now;
}
// A photo of `pix`, unpacked by it: `unpack` is told where the pixels go, `gone` that nobody needs the photo.
struct Unpacking {
    uint64_t photo;
    const SkPixmap& to;
    bool done = false;
};
using Unpack = void (*)(uint64_t);
using Gone = void (*)(uint64_t);
class PhotoImage final : public SkImageGenerator {
public:
    PhotoImage(const SkImageInfo& i, uint64_t photo, Unpack unpack, Gone gone) : SkImageGenerator(i), photo(photo), unpack(unpack), gone(gone) {}
    ~PhotoImage() override {
        {
            std::lock_guard<std::mutex> hold(names_lock());
            names().erase(name);
        }
        gone(photo);
    }
    static std::mutex& names_lock() { static std::mutex m; return m; }
    // Which photo the image of a number is.
    static std::unordered_map<uint32_t, uint64_t>& names() { static auto* m = new std::unordered_map<uint32_t, uint64_t>; return *m; }
    void is_of(uint32_t image) {
        std::lock_guard<std::mutex> hold(names_lock());
        names()[name = image] = photo;
    }

private:
    uint64_t photo;
    uint32_t name = 0;
    Unpack unpack;
    Gone gone;
    std::chrono::steady_clock::time_point last{};
    bool onGetPixels(const SkImageInfo& want, void* px, size_t row, const Options&) override {
        note_unpacking(last);
        SkPixmap out(want.makeColorSpace(nullptr), px, row);
        Unpacking job{photo, out};
        unpack(reinterpret_cast<uint64_t>(&job));
        return job.done;
    }
};
class FileImage final : public SkImageGenerator {
public:
    static sk_sp<SkImage> make(sk_sp<const SkData> d, SkEncodedOrigin way) {
        static std::once_flag once;
        std::call_once(once, [] { SkGraphics::SetResourceCacheTotalByteLimit(UNPACKED); });
        auto codec = SkCodec::MakeFromData(d);
        if (!codec) return nullptr;
        // Colours are taken as sRGB whatever profile the file has.
        SkImageInfo info = codec->getInfo().makeColorType(kN32_SkColorType).makeColorSpace(SkColorSpace::MakeSRGB());
        if (info.alphaType() == kUnpremul_SkAlphaType) info = info.makeAlphaType(kPremul_SkAlphaType);
        if (SkEncodedOriginSwapsWidthHeight(way)) info = SkPixmapUtils::SwapWidthHeight(info);
        return SkImages::DeferredFromGenerator(std::unique_ptr<SkImageGenerator>(new FileImage(info, std::move(d), std::move(codec), way)));
    }

private:
    sk_sp<const SkData> data;
    std::unique_ptr<SkCodec> codec;
    SkEncodedOrigin way;
    std::chrono::steady_clock::time_point last{};

    FileImage(const SkImageInfo& i, sk_sp<const SkData> d, std::unique_ptr<SkCodec> c, SkEncodedOrigin way)
        : SkImageGenerator(i), data(std::move(d)), codec(std::move(c)), way(way) {}
    sk_sp<const SkData> onRefEncodedData() override { return way == kTopLeft_SkEncodedOrigin ? data : nullptr; }
    bool onGetPixels(const SkImageInfo& want, void* px, size_t row, const Options&) override {
        note_unpacking(last);
        SkPixmap out(want.makeColorSpace(nullptr), px, row);
        auto unpack = [&](const SkPixmap& to) {
            auto r = codec->getPixels(to);
            return r == SkCodec::kSuccess || r == SkCodec::kIncompleteInput || r == SkCodec::kErrorInInput;
        };
        if (way == kTopLeft_SkEncodedOrigin) return unpack(out);
        SkBitmap flat;
        SkImageInfo info = SkEncodedOriginSwapsWidthHeight(way) ? SkPixmapUtils::SwapWidthHeight(out.info()) : out.info();
        return flat.tryAllocPixels(info) && unpack(flat.pixmap()) && SkPixmapUtils::Orient(out, flat.pixmap(), way);
    }
};
// `way`: 1 to 8 as EXIF counts them. Null when it is no JPEG or PNG.
NK SkImage* nk_image_file(const uint8_t* p, size_t n, int32_t way) {
    return FileImage::make(take(p, n), static_cast<SkEncodedOrigin>(way >= 1 && way <= 8 ? way : 1)).release();
}
NK void nk_image_retain(SkImage* i) { SkSafeRef(i); }
NK void nk_image_free(SkImage* i) { SkSafeUnref(i); }
NK int32_t nk_image_width(SkImage* i) { return i->width(); }
NK int32_t nk_image_height(SkImage* i) { return i->height(); }
NK uint32_t nk_image_id(SkImage* i) { return i->uniqueID(); }
NK int32_t nk_image_read(SkImage* i, int32_t x, int32_t y, int32_t w, int32_t h, uint8_t* out, size_t n) {
    if (n < static_cast<size_t>(w) * h * 4) return 0;
    auto info = SkImageInfo::Make(w, h, kRGBA_8888_SkColorType, kUnpremul_SkAlphaType);
    return i->readPixels(nullptr, info, out, w * 4, x, y);
}
NK int32_t nk_image_bgra(SkImage* i, int32_t x, int32_t y, int32_t w, int32_t h, uint8_t* out, size_t n) {
    if (n < static_cast<size_t>(w) * h * 4) return 0;
    return i->readPixels(nullptr, SkImageInfo::Make(w, h, kBGRA_8888_SkColorType, kPremul_SkAlphaType), out, w * 4, x, y);
}
NK SkImage* nk_image_photo(uint64_t photo, int32_t w, int32_t h, int32_t opaque, Unpack unpack, Gone gone) {
    SkGraphics::SetResourceCacheTotalByteLimit(std::max(UNPACKED, SkGraphics::GetResourceCacheTotalByteLimit()));
    auto info = SkImageInfo::Make(w, h, kN32_SkColorType, opaque ? kOpaque_SkAlphaType : kPremul_SkAlphaType, SkColorSpace::MakeSRGB());
    std::unique_ptr<PhotoImage> g(new PhotoImage(info, photo, unpack, gone));
    auto* own = g.get();
    auto i = SkImages::DeferredFromGenerator(std::move(g));
    if (i) own->is_of(i->uniqueID());
    return i.release();
}
NK uint64_t nk_image_photo_of(SkImage* i) {
    std::lock_guard<std::mutex> hold(PhotoImage::names_lock());
    auto at = PhotoImage::names().find(i->uniqueID());
    return at == PhotoImage::names().end() ? 0 : at->second;
}
NK int32_t nk_image_own_wanted() {
    static const char* how = std::getenv("NAPKIN_CODECS");
    return !how || std::strcmp(how, "skia") != 0;
}
NK uint64_t nk_unpack_photo(Unpacking* u) { return u->photo; }
NK void nk_unpack_put(Unpacking* u, int32_t w, int32_t h, const uint8_t* px, size_t n) {
    if (w != u->to.width() || h != u->to.height() || n < static_cast<size_t>(w) * h * 4) return;
    auto alpha = u->to.alphaType() == kOpaque_SkAlphaType ? kOpaque_SkAlphaType : kUnpremul_SkAlphaType;
    u->done = SkPixmap(SkImageInfo::Make(w, h, kRGBA_8888_SkColorType, alpha), px, w * 4).readPixels(u->to);
}
NK SkImage* nk_image_mipmapped(SkImage* i) { return i->withDefaultMipmaps().release(); }
NK SkImage* nk_image_scaled(SkImage* i, int32_t w, int32_t h, int32_t s) {
    auto surf = SkSurfaces::Raster(SkImageInfo::MakeN32Premul(w, h));
    if (!surf) return nullptr;
    surf->getCanvas()->drawImageRect(i, SkRect::MakeIWH(w, h), sampling(s));
    return surf->makeImageSnapshot().release();
}
NK int64_t nk_image_png(SkImage* i, int32_t level, int32_t all_filters) {
    SkPngEncoder::Options o;
    if (level >= 0) o.fZLibLevel = level;
    if (!all_filters) o.fFilterFlags = SkPngEncoder::FilterFlag::kSub;
    return give(SkPngEncoder::Encode(nullptr, i, o).get());
}
// downsample: 0 = 4:2:0, 1 = 4:2:2, 2 = 4:4:4. gray: one byte per pixel input.
NK int64_t nk_jpeg_encode(int32_t w, int32_t h, int32_t gray, const uint8_t* px, size_t n, int32_t quality,
                          int32_t downsample) {
    size_t bpp = gray ? 1 : 4;
    if (w <= 0 || h <= 0 || n < static_cast<size_t>(w) * h * bpp) return -1;
    auto info = SkImageInfo::Make(w, h, gray ? kGray_8_SkColorType : kRGBA_8888_SkColorType, kOpaque_SkAlphaType);
    SkJpegEncoder::Options o;
    o.fQuality = quality;
    o.fDownsample = static_cast<SkJpegEncoder::Downsample>(downsample);
    SkDynamicMemoryWStream s;
    if (!SkJpegEncoder::Encode(&s, SkPixmap(info, px, w * bpp), o)) return -1;
    return give(s.detachAsData().get());
}

// ---- paths

NK Path* nk_path_new() {
    auto p = std::make_unique<Path>();
    Path* raw = p.get();
    pool().paths.push_back(std::move(p));
    return raw;
}
// Skia's own verbs: 0 move, 1 line, 2 quad, 3 conic, 4 cubic, 5 close.
NK Path* nk_path_raw(const uint8_t* verbs, size_t nv, const float* xy, size_t n, const float* w, size_t nw, int32_t even_odd) {
    Path* p = nk_path_new();
    auto pts = reinterpret_cast<const SkPoint*>(xy);
    size_t at = 0, k = 0, count = n / 2;
    static const uint8_t takes[] = {1, 1, 2, 2, 3, 0};
    for (size_t i = 0; i < nv; i++) {
        if (verbs[i] > 5 || at + takes[verbs[i]] > count || (verbs[i] == 3 && k >= nw)) break;
        const SkPoint* q = pts + at;
        switch (verbs[i]) {
            case 0: p->b.moveTo(q[0]); break;
            case 1: p->b.lineTo(q[0]); break;
            case 2: p->b.quadTo(q[0], q[1]); break;
            case 3: p->b.conicTo(q[0], q[1], w[k++]); break;
            case 4: p->b.cubicTo(q[0], q[1], q[2]); break;
            default: p->b.close();
        }
        at += takes[verbs[i]];
    }
    p->b.setFillType(even_odd ? SkPathFillType::kEvenOdd : SkPathFillType::kWinding);
    return p;
}
static Path* path_of(const SkPath& s) {
    Path* p = nk_path_new();
    p->b = SkPathBuilder(s);
    return p;
}
NK void nk_path_fill_type(Path* p, int32_t evenodd) {
    p->b.setFillType(evenodd ? SkPathFillType::kEvenOdd : SkPathFillType::kWinding);
}
NK void nk_path_move(Path* p, float x, float y) { p->b.moveTo(x, y); }
NK void nk_path_line(Path* p, float x, float y) { p->b.lineTo(x, y); }
NK void nk_path_quad(Path* p, float a, float b, float x, float y) { p->b.quadTo(a, b, x, y); }
NK void nk_path_cubic(Path* p, float a, float b, float c, float d, float x, float y) { p->b.cubicTo(a, b, c, d, x, y); }
NK void nk_path_arc_svg(Path* p, float rx, float ry, float rot, int32_t large, int32_t sweep, float x, float y) {
    p->b.arcTo({rx, ry}, rot, large ? SkPathBuilder::kLarge_ArcSize : SkPathBuilder::kSmall_ArcSize,
               sweep ? SkPathDirection::kCW : SkPathDirection::kCCW, {x, y});
}
NK void nk_path_arc(Path* p, float x, float y, float w, float h, float start, float sweep, int32_t force_move) {
    p->b.arcTo(SkRect::MakeXYWH(x, y, w, h), start, sweep, force_move != 0);
}
NK void nk_path_close(Path* p) { p->b.close(); }
NK void nk_path_rect(Path* p, float x, float y, float w, float h) { p->b.addRect(SkRect::MakeXYWH(x, y, w, h)); }
NK void nk_path_rrect(Path* p, const float* r, size_t, int32_t ccw) {
    p->b.addRRect(rr(r), ccw ? SkPathDirection::kCCW : SkPathDirection::kCW);
}
NK void nk_path_oval(Path* p, float x, float y, float w, float h) { p->b.addOval(SkRect::MakeXYWH(x, y, w, h)); }
NK void nk_path_add(Path* p, Path* other, const float* m, size_t n) {
    SkPath s = other->b.snapshot();
    p->b.addPath(n >= 6 ? s.makeTransform(mx(m)) : s);
}
NK Path* nk_path_transform(Path* p, const float* m, size_t) { return path_of(p->b.snapshot().makeTransform(mx(m))); }
NK Path* nk_path_svg(const char* d, size_t n) {
    std::optional<SkPath> s = SkParsePath::FromSVGString(std::string(d, n).c_str());
    return s ? path_of(*s) : nullptr;
}
NK void nk_path_bounds(Path* p, float* o, size_t) {
    SkRect r = p->b.snapshot().computeTightBounds();
    o[0] = r.x(); o[1] = r.y(); o[2] = r.width(); o[3] = r.height();
}
NK int32_t nk_path_contains(Path* p, float x, float y) { return p->b.snapshot().contains(x, y); }
NK int32_t nk_path_is_empty(Path* p) { return p->b.snapshot().isEmpty(); }
// op: 0 difference, 1 intersect, 2 union, 3 xor, 4 reverse difference
NK Path* nk_path_op(Path* a, Path* b, int32_t op) {
    std::optional<SkPath> r = Op(a->b.snapshot(), b->b.snapshot(), static_cast<SkPathOp>(op));
    return r ? path_of(*r) : nullptr;
}
NK Path* nk_path_outline(Path* p, const NkPaint* paint) {
    return path_of(skpathutils::FillPathWithPaint(p->b.snapshot(), to_paint(paint)));
}
NK float nk_path_length(Path* p) {
    SkContourMeasureIter it(p->b.snapshot(), false);
    float total = 0;
    while (auto c = it.next()) total += c->length();
    return total;
}
// Position and unit tangent at `d` along the path: x, y, tx, ty.
NK int32_t nk_path_at(Path* p, float d, float* o, size_t) {
    SkContourMeasureIter it(p->b.snapshot(), false);
    while (auto c = it.next()) {
        if (d <= c->length()) {
            SkPoint pos; SkVector tan;
            if (!c->getPosTan(d, &pos, &tan)) return 0;
            o[0] = pos.x(); o[1] = pos.y(); o[2] = tan.x(); o[3] = tan.y();
            return 1;
        }
        d -= c->length();
    }
    return 0;
}
// Verbs as (code, points): 0 move 1 line 2 quad 3 cubic 4 close. Conics become quads, or with `exact` a
// 5 with its weight after the points, and the first number is then the fill rule: 1 for even-odd.
NK int64_t nk_path_dump(Path* p, int32_t exact) {
    std::vector<float> v;
    SkPath s = p->b.snapshot();
    if (exact) v.push_back(s.getFillType() == SkPathFillType::kEvenOdd);
    SkPath::Iter it(s, false);
    while (auto rec = it.next()) {
        const SkPoint* q = rec->fPoints.data();
        auto put = [&](SkPoint a) { v.push_back(a.x()); v.push_back(a.y()); };
        switch (rec->fVerb) {
            case SkPathVerb::kMove: v.push_back(0); put(q[0]); break;
            case SkPathVerb::kLine: v.push_back(1); put(q[1]); break;
            case SkPathVerb::kQuad: v.push_back(2); put(q[1]); put(q[2]); break;
            case SkPathVerb::kConic: {
                if (exact) { v.push_back(5); put(q[1]); put(q[2]); v.push_back(rec->conicWeight()); break; }
                SkPoint out[5];
                int n = SkPath::ConvertConicToQuads(q[0], q[1], q[2], rec->conicWeight(), out, 1);
                for (int i = 0; i < n; i++) { v.push_back(2); put(out[1 + 2 * i]); put(out[2 + 2 * i]); }
                break;
            }
            case SkPathVerb::kCubic: v.push_back(3); put(q[1]); put(q[2]); put(q[3]); break;
            case SkPathVerb::kClose: v.push_back(4); break;
        }
    }
    return give(v.data(), v.size() * sizeof(float));
}

// ---- shaders, filters

// kind: 0 linear (x0,y0,x1,y1), 1 radial (cx,cy,r,fx,fy,fr), 2 sweep (cx,cy,startDeg,endDeg)
// colors: rgba floats, unpremultiplied. space: SkGradient::Interpolation::ColorSpace, hue likewise.
NK SkShader* nk_gradient(int32_t kind, const float* geo, size_t ngeo, const float* colors, size_t nc, const float* pos,
                         size_t np, int32_t tile, int32_t premul, int32_t space, int32_t hue, const float* m,
                         size_t nm) {
    size_t n = nc / 4;
    if (n == 0) return nullptr;
    auto* c = reinterpret_cast<const SkColor4f*>(colors);
    SkGradient::Interpolation ip;
    ip.fInPremul = premul ? SkGradient::Interpolation::InPremul::kYes : SkGradient::Interpolation::InPremul::kNo;
    ip.fColorSpace = static_cast<SkGradient::Interpolation::ColorSpace>(space);
    ip.fHueMethod = static_cast<SkGradient::Interpolation::HueMethod>(hue);
    SkGradient g(SkGradient::Colors({c, n}, np == n ? SkSpan<const float>(pos, np) : SkSpan<const float>(),
                                    static_cast<SkTileMode>(tile), SkColorSpace::MakeSRGB()),
                 ip);
    SkMatrix lm = nm >= 6 ? mx(m) : SkMatrix::I();
    sk_sp<SkShader> s;
    if (kind == 0 && ngeo >= 4) {
        SkPoint p[2] = {{geo[0], geo[1]}, {geo[2], geo[3]}};
        s = SkShaders::LinearGradient(p, g, &lm);
    } else if (kind == 1 && ngeo >= 6) {
        SkPoint ctr{geo[0], geo[1]}, focal{geo[3], geo[4]};
        if (ctr == focal && geo[5] == 0) s = SkShaders::RadialGradient(ctr, geo[2], g, &lm);
        else s = SkShaders::TwoPointConicalGradient(focal, geo[5], ctr, geo[2], g, &lm);
    } else if (kind == 2 && ngeo >= 4) {
        s = SkShaders::SweepGradient({geo[0], geo[1]}, geo[2], geo[3], g, &lm);
    }
    return keep(std::move(s));
}
NK SkShader* nk_shader_image(SkImage* i, int32_t tx, int32_t ty, int32_t s, const float* m, size_t nm) {
    SkMatrix lm = nm >= 6 ? mx(m) : SkMatrix::I();
    return keep(i->makeShader(static_cast<SkTileMode>(tx), static_cast<SkTileMode>(ty), sampling(s), &lm));
}
NK SkShader* nk_shader_picture(SkPicture* p, float x, float y, float w, float h, const float* m, size_t nm) {
    SkMatrix lm = nm >= 6 ? mx(m) : SkMatrix::I();
    SkRect tile = SkRect::MakeXYWH(x, y, w, h);
    return keep(p->makeShader(SkTileMode::kRepeat, SkTileMode::kRepeat, SkFilterMode::kLinear, &lm, &tile));
}
NK SkShader* nk_shader_noise(int32_t fractal, float fx, float fy, int32_t octaves, float seed, int32_t tw, int32_t th) {
    SkISize t{tw, th};
    const SkISize* tp = tw > 0 && th > 0 ? &t : nullptr;
    return keep(fractal ? SkShaders::MakeFractalNoise(fx, fy, octaves, seed, tp)
                        : SkShaders::MakeTurbulence(fx, fy, octaves, seed, tp));
}
NK SkPathEffect* nk_dash(const float* iv, size_t n, float phase) { return keep(SkDashPathEffect::Make({iv, n}, phase)); }

NK SkColorFilter* nk_cf_matrix(const float* m, size_t) { return keep(SkColorFilters::Matrix(m)); }
NK SkColorFilter* nk_cf_table(const uint8_t* a, size_t, const uint8_t* r, size_t, const uint8_t* g, size_t,
                              const uint8_t* b, size_t) {
    return keep(SkColorFilters::TableARGB(a, r, g, b));
}
NK SkColorFilter* nk_cf_luma() { return keep(SkLumaColorFilter::Make()); }
NK SkColorFilter* nk_cf_to_linear(int32_t back) {
    return keep(back ? SkColorFilters::LinearToSRGBGamma() : SkColorFilters::SRGBToLinearGamma());
}
NK SkColorFilter* nk_cf_blend(float r, float g, float b, float a, int32_t mode) {
    return keep(SkColorFilters::Blend(SkColor4f{r, g, b, a}, nullptr, static_cast<SkBlendMode>(mode)));
}
NK SkColorFilter* nk_cf_compose(SkColorFilter* outer, SkColorFilter* inner) {
    return keep(SkColorFilters::Compose(sk_ref_sp(outer), sk_ref_sp(inner)));
}

static sk_sp<SkImageFilter> in(SkImageFilter* f) { return sk_ref_sp(f); }
static SkImageFilters::CropRect crop(const float* c, size_t n) {
    return n >= 4 ? SkImageFilters::CropRect(xywh(c)) : SkImageFilters::CropRect();
}
NK SkImageFilter* nk_if_blur(float sx, float sy, int32_t tile, SkImageFilter* i, const float* c, size_t n) {
    return keep(SkImageFilters::Blur(sx, sy, static_cast<SkTileMode>(tile), in(i), crop(c, n)));
}
NK SkImageFilter* nk_if_shadow(float dx, float dy, float sx, float sy, float r, float g, float b, float a, int32_t only,
                               SkImageFilter* i, const float* c, size_t n) {
    SkColor4f col{r, g, b, a};
    return keep(only ? SkImageFilters::DropShadowOnly(dx, dy, sx, sy, col, nullptr, in(i), crop(c, n))
                     : SkImageFilters::DropShadow(dx, dy, sx, sy, col, nullptr, in(i), crop(c, n)));
}
NK SkImageFilter* nk_if_color(SkColorFilter* f, SkImageFilter* i, const float* c, size_t n) {
    return keep(SkImageFilters::ColorFilter(sk_ref_sp(f), in(i), crop(c, n)));
}
NK SkImageFilter* nk_if_compose(SkImageFilter* outer, SkImageFilter* inner) {
    return keep(SkImageFilters::Compose(in(outer), in(inner)));
}
NK SkImageFilter* nk_if_offset(float dx, float dy, SkImageFilter* i, const float* c, size_t n) {
    return keep(SkImageFilters::Offset(dx, dy, in(i), crop(c, n)));
}
NK SkImageFilter* nk_if_blend(int32_t mode, SkImageFilter* bg, SkImageFilter* fg, const float* c, size_t n) {
    return keep(SkImageFilters::Blend(static_cast<SkBlendMode>(mode), in(bg), in(fg), crop(c, n)));
}
NK SkImageFilter* nk_if_arithmetic(float k1, float k2, float k3, float k4, SkImageFilter* bg, SkImageFilter* fg,
                                   const float* c, size_t n) {
    return keep(SkImageFilters::Arithmetic(k1, k2, k3, k4, true, in(bg), in(fg), crop(c, n)));
}
NK SkImageFilter* nk_if_merge(const uint64_t* f, size_t nf, const float* c, size_t n) {
    std::vector<sk_sp<SkImageFilter>> v;
    for (size_t i = 0; i < nf; i++) v.push_back(in(reinterpret_cast<SkImageFilter*>(f[i])));
    return keep(SkImageFilters::Merge(v.data(), static_cast<int>(nf), crop(c, n)));
}
NK SkImageFilter* nk_if_shader(SkShader* s, const float* c, size_t n) {
    return keep(SkImageFilters::Shader(sk_ref_sp(s), SkImageFilters::Dither::kNo, crop(c, n)));
}
NK SkImageFilter* nk_if_morphology(int32_t dilate, float rx, float ry, SkImageFilter* i, const float* c, size_t n) {
    return keep(dilate ? SkImageFilters::Dilate(rx, ry, in(i), crop(c, n))
                       : SkImageFilters::Erode(rx, ry, in(i), crop(c, n)));
}
NK SkImageFilter* nk_if_displace(int32_t xc, int32_t yc, float scale, SkImageFilter* map, SkImageFilter* i,
                                 const float* c, size_t n) {
    return keep(SkImageFilters::DisplacementMap(static_cast<SkColorChannel>(xc), static_cast<SkColorChannel>(yc), scale,
                                                in(map), in(i), crop(c, n)));
}
NK SkImageFilter* nk_if_convolve(int32_t w, int32_t h, const float* k, size_t, float gain, float bias, int32_t ox,
                                 int32_t oy, int32_t tile, int32_t alpha, SkImageFilter* i, const float* c, size_t n) {
    return keep(SkImageFilters::MatrixConvolution({w, h}, k, gain, bias, {ox, oy}, static_cast<SkTileMode>(tile),
                                                  alpha != 0, in(i), crop(c, n)));
}
NK SkImageFilter* nk_if_tile(const float* src, size_t, const float* dst, size_t, SkImageFilter* i) {
    return keep(SkImageFilters::Tile(xywh(src), xywh(dst), in(i)));
}
NK SkImageFilter* nk_if_image(SkImage* img, const float* src, size_t, const float* dst, size_t, int32_t s) {
    return keep(SkImageFilters::Image(sk_ref_sp(img), xywh(src), xywh(dst), sampling(s)));
}
NK SkImageFilter* nk_if_picture(SkPicture* p, float x, float y, float w, float h) {
    return keep(SkImageFilters::Picture(sk_ref_sp(p), SkRect::MakeXYWH(x, y, w, h)));
}
NK SkImageFilter* nk_if_crop(const float* r, size_t, SkImageFilter* i) {
    return keep(SkImageFilters::Crop(xywh(r), in(i)));
}
// light: 0 distant (dir xyz), 1 point (pos xyz), 2 spot (pos xyz, target xyz, exponent, cutoff)
NK SkImageFilter* nk_if_light(int32_t light, int32_t specular, const float* l, size_t, uint32_t argb, float scale,
                              float k, float shininess, SkImageFilter* i, const float* c, size_t n) {
    SkPoint3 a{l[0], l[1], l[2]};
    auto cr = crop(c, n);
    if (light == 0)
        return keep(specular ? SkImageFilters::DistantLitSpecular(a, argb, scale, k, shininess, in(i), cr)
                             : SkImageFilters::DistantLitDiffuse(a, argb, scale, k, in(i), cr));
    if (light == 1)
        return keep(specular ? SkImageFilters::PointLitSpecular(a, argb, scale, k, shininess, in(i), cr)
                             : SkImageFilters::PointLitDiffuse(a, argb, scale, k, in(i), cr));
    SkPoint3 t{l[3], l[4], l[5]};
    return keep(specular ? SkImageFilters::SpotLitSpecular(a, t, l[6], l[7], argb, scale, k, shininess, in(i), cr)
                         : SkImageFilters::SpotLitDiffuse(a, t, l[6], l[7], argb, scale, k, in(i), cr));
}

// ---- typefaces

// Whether the system has a family. Any other question about one that macOS offers for download, as
// "Kaiti SC", starts that download and waits for it, maybe for ever.
static bool has_family(const std::string& name) {
#ifdef __APPLE__
    static std::mutex lock;
    static std::unordered_map<std::string, bool> known;
    std::lock_guard<std::mutex> guard(lock);
    if (name.empty() || known.count(name)) return true;
    CFStringRef family = CFStringCreateWithBytes(nullptr, reinterpret_cast<const UInt8*>(name.data()), static_cast<CFIndex>(name.size()), kCFStringEncodingUTF8, false);
    if (!family) return false;
    const void* keys[2] = {kCTFontFamilyNameAttribute, kCTFontEnabledAttribute};
    const void* values[2] = {family, kCFBooleanTrue};
    CFDictionaryRef wanted = CFDictionaryCreate(nullptr, keys, values, 2, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    CFSetRef all = CFSetCreate(nullptr, keys, 2, &kCFTypeSetCallBacks);
    CTFontDescriptorRef like = CTFontDescriptorCreateWithAttributes(wanted);
    CFArrayRef found = CTFontDescriptorCreateMatchingFontDescriptors(like, all);
    bool yes = found && CFArrayGetCount(found) > 0;
    if (found) CFRelease(found);
    CFRelease(like);
    CFRelease(all);
    CFRelease(wanted);
    CFRelease(family);
    // One that is missing may be installed later.
    if (yes) known[name] = true;
    return yes;
#else
    return true;
#endif
}

NK Face* nk_face_match(const char* family, size_t n, int32_t weight, int32_t width, int32_t slant) {
    if (!has_family(std::string(family, n))) return nullptr;
    return intern(mgr()->matchFamilyStyle(std::string(family, n).c_str(), SkFontStyle(weight, width, static_cast<SkFontStyle::Slant>(slant))));
}
NK Face* nk_face_default(int32_t weight, int32_t width, int32_t slant) {
    return intern(mgr()->legacyMakeTypeface(nullptr, SkFontStyle(weight, width, static_cast<SkFontStyle::Slant>(slant))));
}
NK Face* nk_face_for_char(const char* family, size_t nf, int32_t weight, int32_t width, int32_t slant,
                          const char* lang, size_t nl, int32_t cp) {
    std::string fam(family, nf), lg(lang, nl);
    const char* langs[1] = {lg.c_str()};
    if (!has_family(fam)) nf = 0;
    return intern(mgr()->matchFamilyStyleCharacter(nf ? fam.c_str() : nullptr,
                                                   SkFontStyle(weight, width, static_cast<SkFontStyle::Slant>(slant)),
                                                   langs, nl ? 1 : 0, cp));
}
NK Face* nk_face_from_data(const uint8_t* p, size_t n, int32_t index) {
    return intern(mgr()->makeFromData(take(p, n), index));
}
// A face of a font file, made when something is first asked of Skia about it: `txt` reads fonts itself, and
// most faces it looks at are never drawn. The same file, name and place give the same face. `bytes` is the
// file where it is no system font; whoever hands it over keeps it for good.
NK Face* nk_face_later(const char* path, size_t np, int32_t index, const char* name, size_t nn, const uint8_t* bytes, size_t nb,
                       const uint32_t* tags, size_t nt, const float* values, size_t) {
    Later l;
    l.path.assign(path, np);
    l.index = index;
    l.name.assign(name, nn);
    l.bytes = nb > 0 ? bytes : nullptr;
    l.size = nb;
    for (size_t i = 0; i < nt; i++) l.place.push_back({tags[i], values[i]});
    std::string key = l.path + '\0' + l.name + '\0';
    auto add = [&key](const void* p, size_t n) { key.append(static_cast<const char*>(p), n); };
    if (nb > 0) add(&bytes, sizeof bytes);
    add(&index, sizeof index);
    add(tags, nt * 4);
    add(values, nt * 4);
    static auto* made = new std::unordered_map<std::string, Face*>();
    static uint32_t next = 0x80000000;  // Skia counts its own from 1
    std::lock_guard<std::mutex> lock(face_mutex);
    auto& at = (*made)[key];
    if (!at) {
        auto& slot = faces()[++next];
        slot = std::make_unique<Face>();
        slot->id = next;
        slot->later = std::make_unique<Later>(std::move(l));
        at = slot.get();
    }
    return at;
}
// A number the whole process shares; 0 until somebody sets it.
static std::atomic<uint64_t> shared_numbers[8];
NK uint64_t nk_shared(int32_t slot, uint64_t value) {
    auto& kept = shared_numbers[slot & 7];
    uint64_t none = 0;
    if (value && kept.compare_exchange_strong(none, value)) {
        kept.notify_all();
        return value;
    }
    return kept.load();
}
// The same, once somebody has set it.
NK uint64_t nk_shared_wait(int32_t slot) {
    auto& kept = shared_numbers[slot & 7];
    kept.wait(0);
    return kept.load();
}
// 1 for the first who asks, 0 for all others.
NK int32_t nk_claim(int32_t slot) {
    static std::atomic<bool> taken[4];
    return taken[slot & 3].exchange(true) ? 0 : 1;
}
// Has the system's font drawing started on a thread of its own, 10 to 30 ms on macOS that the first text would
// wait for. Once for the process.
NK int32_t nk_warm() {
#ifdef __APPLE__
    static std::once_flag once;
    std::call_once(once, [] {
        std::thread([] {
            CTFontRef f = CTFontCreateUIFontForLanguage(kCTFontUIFontSystem, 0, nullptr);
            if (!f) return;
            SkFont font(SkMakeTypefaceFromCTFont(f), 16);
            CFRelease(f);
            auto s = SkSurfaces::Raster(SkImageInfo::MakeN32Premul(16, 16));
            if (s) s->getCanvas()->drawSimpleText("a", 1, SkTextEncoding::kUTF8, 2, 12, font, SkPaint());
        }).detach();
    });
#endif
    return 0;
}
NK Face* nk_face_with_axes(Face* f, const uint32_t* tags, size_t n, const float* values, size_t) {
    std::vector<SkFontArguments::VariationPosition::Coordinate> c;
    for (size_t i = 0; i < n; i++) c.push_back({tags[i], values[i]});
    SkFontArguments args;
    args.setVariationDesignPosition({c.data(), static_cast<int>(c.size())});
    return intern(f->tf()->makeClone(args));
}
// tag, min, default, max, hidden for each axis (tag as a u32 stored in f32 bits).
NK int64_t nk_face_axes(Face* f) {
    int n = f->tf()->getVariationDesignParameters({});
    if (n <= 0) return give("", 0);
    std::vector<SkFontParameters::Variation::Axis> a(n);
    n = f->tf()->getVariationDesignParameters({a.data(), a.size()});
    std::vector<uint32_t> v;
    auto bits = [](float x) { uint32_t u; memcpy(&u, &x, 4); return u; };
    for (int i = 0; i < n; i++) {
        v.push_back(a[i].tag); v.push_back(bits(a[i].min)); v.push_back(bits(a[i].def));
        v.push_back(bits(a[i].max)); v.push_back(a[i].isHidden());
    }
    return give(v.data(), v.size() * 4);
}
NK int64_t nk_face_position(Face* f) {
    int n = f->tf()->getVariationDesignPosition({});
    if (n <= 0) return give("", 0);
    std::vector<SkFontArguments::VariationPosition::Coordinate> c(n);
    n = f->tf()->getVariationDesignPosition({c.data(), c.size()});
    std::vector<uint32_t> v;
    for (int i = 0; i < n; i++) { uint32_t u; memcpy(&u, &c[i].value, 4); v.push_back(c[i].axis); v.push_back(u); }
    return give(v.data(), v.size() * 4);
}
NK Face* nk_face_numbered(uint32_t id) { return face_numbered(id); }
// A tenth of a millisecond for others.
NK void nk_nap() { std::this_thread::sleep_for(std::chrono::microseconds(100)); }
NK uint32_t nk_face_id(Face* f) { return f->id; }
NK int32_t nk_face_upem(Face* f) { return f->upem(); }
NK int32_t nk_face_glyph(Face* f, int32_t cp) { return f->tf()->unicharToGlyph(cp); }
NK int64_t nk_face_family(Face* f) {
    SkString s;
    f->tf()->getFamilyName(&s);
    return give(s.c_str(), s.size());
}
// weight, width, slant, fixed pitch
NK void nk_face_style(Face* f, int32_t* o, size_t) {
    SkFontStyle s = f->tf()->fontStyle();
    o[0] = s.weight(); o[1] = s.width(); o[2] = s.slant(); o[3] = f->tf()->isFixedPitch();
}
NK int64_t nk_face_table(Face* f, uint32_t tag) { return give(f->tf()->copyTableData(tag).get()); }

NK int32_t nk_family_count() { return mgr()->countFamilies(); }
NK int64_t nk_family_name(int32_t i) {
    SkString s;
    mgr()->getFamilyName(i, &s);
    return give(s.c_str(), s.size());
}
// weight, width, slant per style
NK int64_t nk_family_styles(const char* family, size_t n) {
    if (!has_family(std::string(family, n))) return give(nullptr, 0);
    auto set = mgr()->matchFamily(std::string(family, n).c_str());
    std::vector<int32_t> v;
    for (int i = 0; set && i < set->count(); i++) {
        SkFontStyle s;
        set->getStyle(i, &s, nullptr);
        v.push_back(s.weight()); v.push_back(s.width()); v.push_back(s.slant());
    }
    return give(v.data(), v.size() * 4);
}

// ---- text

// ascent (negative), descent, leading, cap height, x height, underline pos, underline thickness,
// strikeout pos, strikeout thickness, average char width, max char width, top, bottom
NK void nk_font_metrics(const NkFont* f, float* o, size_t) {
    SkFontMetrics m;
    to_font(f).getMetrics(&m);
    float v[13] = {m.fAscent, m.fDescent, m.fLeading, m.fCapHeight, m.fXHeight, m.fUnderlinePosition,
                   m.fUnderlineThickness, m.fStrikeoutPosition, m.fStrikeoutThickness, m.fAvgCharWidth,
                   m.fMaxCharWidth, m.fTop, m.fBottom};
    memcpy(o, v, sizeof v);
}
NK float nk_measure(const NkFont* f, const char* t, size_t n) {
    return to_font(f).measureText(t, n, SkTextEncoding::kUTF8);
}
NK size_t nk_glyphs(const NkFont* f, const char* t, size_t n, uint16_t* out, size_t cap) {
    return to_font(f).textToGlyphs(t, n, SkTextEncoding::kUTF8, {out, cap});
}
NK void nk_glyph_widths(const NkFont* f, const uint16_t* ids, size_t n, float* out, size_t cap) {
    to_font(f).getWidths({ids, n}, {out, cap});
}
// x, y, w, h per glyph
NK void nk_glyph_bounds(const NkFont* f, const uint16_t* ids, size_t n, float* out, size_t) {
    std::vector<SkRect> r(n);
    to_font(f).getBounds({ids, n}, {r.data(), n}, nullptr);
    for (size_t i = 0; i < n; i++) {
        out[4 * i] = r[i].x(); out[4 * i + 1] = r[i].y(); out[4 * i + 2] = r[i].width(); out[4 * i + 3] = r[i].height();
    }
}
NK Path* nk_glyph_path(const NkFont* f, uint16_t id) {
    std::optional<SkPath> p = to_font(f).getPath(id);
    return p ? path_of(*p) : nk_path_new();
}
NK void nk_draw_str(SkCanvas* c, const char* t, size_t n, float x, float y, const NkFont* f, const NkPaint* p) {
    c->drawSimpleText(t, n, SkTextEncoding::kUTF8, x, y, to_font(f), to_paint(p));
}
NK void nk_draw_glyphs(SkCanvas* c, const uint16_t* ids, size_t n, const float* xy, size_t, float x, float y,
                       const NkFont* f, const NkPaint* p) {
    if (n == 0) return;
    c->drawGlyphs({ids, n}, {reinterpret_cast<const SkPoint*>(xy), n}, {x, y}, to_font(f), to_paint(p));
}

struct NkGlyph {
    uint32_t id, cluster;  // cluster: byte offset into the text given
    float dx, dy, ax, ay;  // offset and advance, y down, in px at `size`
};
// Shapes text[start, end) of one face, script and direction; `text` around it is context.
// `way` is 0 left to right, 1 right to left, 2 upright letters downwards: `ax` is then how far down each
// goes, and `dx, dy` where its horizontal origin is, from the middle of the line at its top. A face
// that says nothing about vertical text has letters `tall` px high with their baseline `up` px down.
// Features: tag, value pairs. Returns the glyph count; read them with nk_take_bytes.
NK int64_t nk_shape(Face* f, float size, const char* text, size_t n, uint32_t start, uint32_t end, uint32_t script,
                    const char* lang, size_t nl, int32_t way, const uint32_t* feat, size_t nf, float up, float tall) {
    hb_font_t* font = hb_of(f);
    if (size > 0) {
        hb_font_t* sized = hb_font_create_sub_font(font);
        hb_font_set_ptem(sized, size);
        font = sized;
    }
    hb_buffer_t* b = hb_buffer_create();
    hb_buffer_set_cluster_level(b, HB_BUFFER_CLUSTER_LEVEL_MONOTONE_CHARACTERS);
    hb_buffer_add_utf8(b, text, static_cast<int>(n), start, static_cast<int>(end - start));
    hb_buffer_set_direction(b, way == 2 ? HB_DIRECTION_TTB : way ? HB_DIRECTION_RTL : HB_DIRECTION_LTR);
    hb_buffer_set_script(b, script ? hb_script_from_iso15924_tag(script) : HB_SCRIPT_COMMON);
    if (nl) hb_buffer_set_language(b, hb_language_from_string(lang, static_cast<int>(nl)));
    std::vector<hb_feature_t> fs;
    for (size_t i = 0; i + 1 < nf; i += 2)
        fs.push_back({feat[i], feat[i + 1], HB_FEATURE_GLOBAL_START, HB_FEATURE_GLOBAL_END});
    hb_shape(font, b, fs.data(), fs.size());
    unsigned count = 0;
    hb_glyph_info_t* info = hb_buffer_get_glyph_infos(b, &count);
    hb_glyph_position_t* pos = hb_buffer_get_glyph_positions(b, &count);
    float k = (size > 0 ? size : 1.0f) / (f->upem() * 64.0f);
    std::vector<NkGlyph> out(count);
    for (unsigned i = 0; i < count; i++)
        out[i] = {info[i].codepoint, info[i].cluster, pos[i].x_offset * k, -pos[i].y_offset * k,
                  pos[i].x_advance * k, -pos[i].y_advance * k};
    if (way == 2) {
        bool own = f->tf()->getTableSize(SkSetFourByteTag('v', 'm', 't', 'x')) > 0;
        for (auto& g : out) {
            if (!own && g.ay != 0) {
                g.ay = tall;
                g.dy = up;
            }
            g.ax = g.ay;
            g.ay = 0;
        }
    }
    hb_buffer_destroy(b);
    if (size > 0) hb_font_destroy(font);
    give(out.data(), out.size() * sizeof(NkGlyph));
    return count;
}

NK void nk_take_glyphs(NkGlyph* out, size_t n) { nk_take_bytes(reinterpret_cast<uint8_t*>(out), n * sizeof(NkGlyph)); }

// Per UTF-8 byte of `t`: SkUnicode::CodeUnitFlags in `flags`, bidi level in `levels`,
// ISO 15924 script tag in `scripts` (Common and Inherited resolved to the run before them).
NK int32_t nk_text_analyze(const char* t, size_t n, int32_t rtl, uint32_t* flags, size_t, uint8_t* levels, size_t,
                           uint32_t* scripts, size_t) {
    if (n == 0) return 1;
    skia_private::TArray<SkUnicode::CodeUnitFlags, true> fl;
    std::string copy(t, n);
    if (!unicode()->computeCodeUnitFlags(copy.data(), static_cast<int>(n), false, &fl)) return 0;
    for (size_t i = 0; i < n; i++) flags[i] = i < static_cast<size_t>(fl.size()) ? static_cast<uint32_t>(fl[i]) : 0;
    memset(levels, rtl ? 1 : 0, n);
    std::vector<SkUnicode::BidiRegion> regions;
    if (unicode()->getBidiRegions(t, static_cast<int>(n),
                                  rtl ? SkUnicode::TextDirection::kRTL : SkUnicode::TextDirection::kLTR, &regions))
        for (auto& r : regions)
            for (size_t i = r.start; i < r.end && i < n; i++) levels[i] = r.level;
    hb_unicode_funcs_t* uf = hb_unicode_funcs_get_default();
    hb_script_t last = HB_SCRIPT_COMMON;
    size_t pending = 0, i = 0;
    while (i < n) {
        size_t j = i;
        SkUnichar cp = 0;
        const char* p = t + i;
        unsigned char c0 = static_cast<unsigned char>(*p);
        int len = c0 < 0x80 ? 1 : c0 < 0xe0 ? 2 : c0 < 0xf0 ? 3 : 4;
        cp = len == 1 ? c0 : c0 & (0x7f >> len);
        for (int k = 1; k < len && i + k < n; k++) cp = (cp << 6) | (static_cast<unsigned char>(p[k]) & 0x3f);
        i = std::min(n, i + len);
        hb_script_t s = hb_unicode_script(uf, cp);
        if (s == HB_SCRIPT_COMMON || s == HB_SCRIPT_INHERITED || s == HB_SCRIPT_UNKNOWN) {
            if (last == HB_SCRIPT_COMMON) continue;
        } else {
            last = s;
        }
        for (size_t k = last == s ? std::min(pending, j) : j; k < i; k++) scripts[k] = hb_script_to_iso15924_tag(last);
        pending = i;
    }
    for (size_t k = pending; k < n; k++) scripts[k] = hb_script_to_iso15924_tag(last);
    return 1;
}
// Next word (kind 0), grapheme (1), line (2) or sentence (3) boundary after each position: offsets as u32.
NK int64_t nk_text_breaks(const char* t, size_t n, int32_t kind) {
    static const SkUnicode::BreakType types[] = {SkUnicode::BreakType::kWords, SkUnicode::BreakType::kGraphemes,
                                                 SkUnicode::BreakType::kLines, SkUnicode::BreakType::kSentences};
    auto it = unicode()->makeBreakIterator(types[kind]);
    std::vector<uint32_t> v;
    if (it && it->setText(t, static_cast<int>(n)))
        for (auto p = it->first(); !it->isDone() && p >= 0; p = it->next()) v.push_back(static_cast<uint32_t>(p));
    return give(v.data(), v.size() * 4);
}

// Where the system's dictionary of language `lang` lets the word `t` be hyphenated: UTF-8 offsets as u32.
// Nothing outside macOS.
NK int64_t nk_text_hyphens(const char* t, size_t n, const char* lang, size_t nl) {
    std::vector<uint32_t> v;
#ifdef __APPLE__
    static std::mutex lock;
    static std::unordered_map<std::string, CFLocaleRef> locales;
    std::lock_guard<std::mutex> guard(lock);
    std::string key(lang, nl);
    auto it = locales.find(key);
    if (it == locales.end()) {
        CFLocaleRef made = nullptr;
        if (CFStringRef id = CFStringCreateWithBytes(nullptr, reinterpret_cast<const UInt8*>(lang), static_cast<CFIndex>(nl), kCFStringEncodingUTF8, false)) {
            made = CFLocaleCreate(nullptr, id);
            CFRelease(id);
        }
        if (made && !CFStringIsHyphenationAvailableForLocale(made)) {
            CFRelease(made);
            made = nullptr;
        }
        it = locales.emplace(key, made).first;
    }
    CFStringRef word = it->second ? CFStringCreateWithBytes(nullptr, reinterpret_cast<const UInt8*>(t), static_cast<CFIndex>(n), kCFStringEncodingUTF8, false) : nullptr;
    if (word) {
        // Asked from every index: going back from one answer to the next skips some.
        CFIndex len = CFStringGetLength(word), last = len;
        for (CFIndex at = len; at > 1; at--) {
            CFIndex next = CFStringGetHyphenationLocationBeforeIndex(word, at, CFRangeMake(0, len), 0, it->second, nullptr);
            if (next == kCFNotFound || next <= 0 || next >= last) continue;
            CFIndex bytes = 0;
            CFStringGetBytes(word, CFRangeMake(0, next), kCFStringEncodingUTF8, 0, false, nullptr, 0, &bytes);
            v.push_back(static_cast<uint32_t>(bytes));
            last = next;
        }
        CFRelease(word);
    }
#else
    (void)t, (void)n, (void)lang, (void)nl;
#endif
    std::reverse(v.begin(), v.end());
    return give(v.data(), v.size() * 4);
}

// ---- PDF

struct NkPdf {
    SkDynamicMemoryWStream out;
    sk_sp<SkDocument> doc;
};
NK NkPdf* nk_pdf_new(const char* title, size_t nt, const char* creator, size_t nc, float dpi, int32_t quality) {
    auto* p = new NkPdf();
    SkPDF::Metadata m = SkPDF::JPEG::MetadataWithCallbacks();
    m.fTitle = SkString(title, nt);
    m.fCreator = SkString(creator, nc);
    m.fRasterDPI = dpi;
    m.fEncodingQuality = quality;
    p->doc = SkPDF::MakeDocument(&p->out, m);
    return p;
}
NK SkCanvas* nk_pdf_page(NkPdf* p, float w, float h) { return p->doc->beginPage(w, h); }
NK void nk_pdf_end_page(NkPdf* p) { p->doc->endPage(); }
NK int64_t nk_pdf_finish(NkPdf* p) {
    p->doc->close();
    p->doc.reset();
    int64_t n = give(p->out.detachAsData().get());
    delete p;
    return n;
}
// Drops an unfinished file without writing the rest of it.
NK void nk_pdf_abort(NkPdf* p) {
    p->doc->abort();
    p->doc.reset();
    delete p;
}

#include "nk_tape.inc"

// ---- GPU (Metal)

#ifdef __APPLE__
NK GrDirectContext* nk_gpu_new(void* device, void* queue) {
    GrMtlBackendContext bc;
    bc.fDevice.retain(device);
    bc.fQueue.retain(queue);
    return GrDirectContexts::MakeMetal(bc).release();
}
NK void nk_gpu_free(GrDirectContext* g) { SkSafeUnref(g); }
NK void nk_gpu_cache_limit(GrDirectContext* g, uint64_t bytes) { g->setResourceCacheLimit(bytes); }
NK uint64_t nk_gpu_cache_used(GrDirectContext* g) {
    int n = 0;
    size_t b = 0;
    g->getResourceCacheUsage(&n, &b);
    return b;
}
NK SkSurface* nk_gpu_wrap_texture(GrDirectContext* g, void* texture, int32_t w, int32_t h, float contrast, float gamma) {
    GrMtlTextureInfo info;
    info.fTexture.retain(texture);
    auto rt = GrBackendRenderTargets::MakeMtl(w, h, info);
    SkSurfaceProps p = props(contrast, gamma);
    return SkSurfaces::WrapBackendRenderTarget(g, rt, kTopLeft_GrSurfaceOrigin, kBGRA_8888_SkColorType, nullptr, &p)
        .release();
}
NK SkSurface* nk_gpu_surface(GrDirectContext* g, int32_t w, int32_t h, float contrast, float gamma) {
    SkSurfaceProps p = props(contrast, gamma);
    return SkSurfaces::RenderTarget(g, skgpu::Budgeted::kYes, SkImageInfo::MakeN32Premul(w, h), 0, &p).release();
}
NK int32_t nk_gpu_flush(GrDirectContext* g, int32_t sync) {
    g->flush();
    return g->submit(sync ? GrSyncCpu::kYes : GrSyncCpu::kNo);
}
NK SkImage* nk_gpu_upload(GrDirectContext* g, SkImage* i, int32_t mips) {
    return SkImages::TextureFromImage(g, i, mips ? skgpu::Mipmapped::kYes : skgpu::Mipmapped::kNo, skgpu::Budgeted::kNo)
        .release();
}
#else
NK void* nk_gpu_new(void*, void*) { return nullptr; }
NK void nk_gpu_free(void*) {}
NK void nk_gpu_cache_limit(void*, uint64_t) {}
NK uint64_t nk_gpu_cache_used(void*) { return 0; }
NK void* nk_gpu_wrap_texture(void*, void*, int32_t, int32_t, float, float) { return nullptr; }
NK void* nk_gpu_surface(void*, int32_t, int32_t, float, float) { return nullptr; }
NK int32_t nk_gpu_flush(void*, int32_t) { return 0; }
NK void* nk_gpu_upload(void*, void*, int32_t) { return nullptr; }
#endif

NK uint64_t nk_live_pool() { return pool().paths.size() + pool().flats.size(); }
NK void nk_purge() { SkGraphics::PurgeAllCaches(); }
NK uint64_t nk_unpacked() { return SkGraphics::GetResourceCacheTotalBytesUsed(); }
NK void nk_purge_pixels() {
    SkGraphics::PurgeResourceCache();
    SkGraphics::SetResourceCacheTotalByteLimit(UNPACKED);
    // Large blocks that were freed stay with the process until it is asked for them.
#if defined(__APPLE__)
    malloc_zone_pressure_relief(nullptr, 0);
#elif defined(__GLIBC__)
    malloc_trim(0);
#endif
}
// Bytes of memory in this computer; 0 when it does not say.
NK uint64_t nk_memory_size() {
#ifdef __APPLE__
    uint64_t n = 0;
    size_t len = sizeof n;
    return sysctlbyname("hw.memsize", &n, &len, nullptr, 0) == 0 ? n : 0;
#else
    long pages = sysconf(_SC_PHYS_PAGES), size = sysconf(_SC_PAGESIZE);
    return pages > 0 && size > 0 ? static_cast<uint64_t>(pages) * static_cast<uint64_t>(size) : 0;
#endif
}
