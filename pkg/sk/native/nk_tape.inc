// A picture as plain numbers, for the PDF writer in `pdfw`: every drawing call with its paint, paths
// as verbs and points, gradients as stops, text as glyphs with the characters they stand for. What
// has no such form (filters, noise, perspective on an image) becomes a picture of its own to be
// drawn as pixels. `sk.Tape` says how to read it.

enum TapeOp : uint32_t {
    T_SAVE = 1, T_RESTORE, T_MATRIX, T_CLIP, T_LAYER, T_PAINT, T_RECT, T_RRECT, T_DRRECT, T_PATH, T_IMAGE, T_GLYPHS, T_URL,
    T_RASTER, T_BACKDROP, T_TILE, T_TILE_END,
};

struct NkBackdrop {
    int before;  // operations of the picture that come before it
    sk_sp<SkImageFilter> filter;
    SkMatrix m;
    SkRect bounds;
};
struct NkTape {
    sk_sp<SkPicture> source;
    std::vector<uint32_t> words;
    std::vector<sk_sp<SkImage>> images;
    std::unordered_map<uint32_t, uint32_t> image_at;
    std::vector<sk_sp<SkPicture>> pictures;
    std::vector<NkBackdrop> backdrops;
    uint32_t tiles = 0;
    int op = -1;  // the operation being played, of the outer picture
};

class TapeCanvas final : public SkNoDrawCanvas {
public:
    TapeCanvas(NkTape* t, const SkIRect& r, bool outer) : SkNoDrawCanvas(r), t(t), outer(outer) { last.push_back(SkMatrix::I()); }

private:
    NkTape* t;
    bool outer;
    std::vector<SkMatrix> last;  // the matrix the tape is at, per save
    std::string note;            // text for the next glyphs
    // While a layer has to become pixels, everything goes here.
    std::unique_ptr<SkPictureRecorder> recorder;
    SkCanvas* sub = nullptr;
    int sub_depth = 0;
    SkRect sub_box;
    int sub_blend = 3;

    void u(uint32_t v) { t->words.push_back(v); }
    void f(float v) { uint32_t b; memcpy(&b, &v, 4); u(b); }
    void pt(SkPoint p) { f(p.x()); f(p.y()); }
    void box(const SkRect& r) { f(r.fLeft); f(r.fTop); f(r.fRight); f(r.fBottom); }
    void mat(const SkMatrix& m) {
        f(m.getScaleX()); f(m.getSkewY()); f(m.getSkewX()); f(m.getScaleY()); f(m.getTranslateX()); f(m.getTranslateY());
    }
    void rrect(const SkRRect& r) {
        SkRect b = r.rect();
        f(b.x()); f(b.y()); f(b.width()); f(b.height());
        for (int i = 0; i < 4; i++) pt(r.radii(static_cast<SkRRect::Corner>(i)));
    }
    // Every operation starts with its kind and how many words follow.
    size_t begin(uint32_t op) { u(op); u(0); return t->words.size(); }
    void end(size_t at) { t->words[at - 1] = static_cast<uint32_t>(t->words.size() - at); }

    void sync_matrix() {
        SkMatrix m = this->getTotalMatrix();
        if (m == last.back()) return;
        last.back() = m;
        size_t at = begin(T_MATRIX);
        mat(m);
        end(at);
    }
    void path(const SkPath& p) {
        u(p.getFillType() == SkPathFillType::kEvenOdd || p.getFillType() == SkPathFillType::kInverseEvenOdd);
        size_t n = t->words.size();
        u(0);
        SkPath::Iter it(p, false);
        while (auto r = it.next()) {
            const SkPoint* q = r->fPoints.data();
            u(static_cast<uint32_t>(r->fVerb));
            switch (r->fVerb) {
                case SkPathVerb::kMove: pt(q[0]); break;
                case SkPathVerb::kLine: pt(q[1]); break;
                case SkPathVerb::kQuad: pt(q[1]); pt(q[2]); break;
                case SkPathVerb::kConic: pt(q[1]); pt(q[2]); f(r->conicWeight()); break;
                case SkPathVerb::kCubic: pt(q[1]); pt(q[2]); pt(q[3]); break;
                case SkPathVerb::kClose: break;
            }
        }
        t->words[n] = static_cast<uint32_t>(t->words.size() - n - 1);
    }
    uint32_t image(const SkImage* i) {
        auto [it, fresh] = t->image_at.try_emplace(i->uniqueID(), static_cast<uint32_t>(t->images.size()));
        if (fresh) t->images.push_back(sk_ref_sp(const_cast<SkImage*>(i)));
        return it->second;
    }
    sk_sp<SkImage> tinted(const SkImage* i, SkColorFilter* cf) {
        auto s = SkSurfaces::Raster(SkImageInfo::MakeN32Premul(i->width(), i->height()));
        if (!s) return nullptr;
        SkPaint p;
        p.setColorFilter(sk_ref_sp(cf));
        s->getCanvas()->drawImage(i, 0, 0, SkSamplingOptions(), &p);
        return s->makeImageSnapshot();
    }

    struct Ink {
        int kind = 0;  // 0 none, 1 gradient, 2 image, 3 tiles
        const SkShaderBase* s = nullptr;
        SkMatrix m;
        sk_sp<SkImage> image;
        uint32_t tile = 0;
        SkColor4f color;
        bool nothing = false;
    };
    // What a shader is, or false when it has to become pixels.
    bool ink_of(const SkPaint& p, Ink* o) {
        SkColorFilter* cf = p.getColorFilter();
        o->color = p.getColor4f();
        const SkShaderBase* s = as_SB(p.getShader());
        o->m = SkMatrix::I();
        while (s && s->type() == SkShaderBase::ShaderType::kLocalMatrix) {
            auto* l = static_cast<const SkLocalMatrixShader*>(s);
            o->m = SkMatrix::Concat(o->m, l->localMatrix());
            s = as_SB(l->wrappedShader());
        }
        if (!s) {
            if (cf) o->color = cf->filterColor4f(o->color, sk_srgb_singleton(), sk_srgb_singleton());
            return true;
        }
        SkColor4f c;
        switch (s->type()) {
            case SkShaderBase::ShaderType::kEmpty: o->nothing = true; return true;
            case SkShaderBase::ShaderType::kColor:
                if (!s->isConstant(&c)) return false;
                c.fA *= o->color.fA;
                o->color = cf ? cf->filterColor4f(c, sk_srgb_singleton(), sk_srgb_singleton()) : c;
                return true;
            case SkShaderBase::ShaderType::kGradientBase: o->kind = 1; break;
            case SkShaderBase::ShaderType::kImage: {
                auto* i = static_cast<const SkImageShader*>(s);
                o->image = i->image();
                if (cf) o->image = tinted(o->image.get(), cf);
                if (!o->image) return false;
                o->kind = 2;
                break;
            }
            case SkShaderBase::ShaderType::kPicture: {
                if (cf) return false;
                auto* i = static_cast<const SkPictureShader*>(s);
                SkRect r = i->tile();
                if (r.isEmpty() || t->tiles > 4096) return false;
                size_t at = begin(T_TILE);
                f(r.width()); f(r.height());
                end(at);
                TapeCanvas in(t, SkRect::MakeWH(r.width(), r.height()).roundOut(), false);
                in.translate(-r.x(), -r.y());
                i->picture()->playback(&in);
                in.restoreToCount(1);
                at = begin(T_TILE_END);
                SkMatrix m = o->m;
                m.preTranslate(r.x(), r.y());
                mat(m);
                end(at);
                o->tile = t->tiles++;
                o->kind = 3;
                break;
            }
            default: return false;
        }
        if (o->m.hasPerspective()) return false;
        o->s = s;
        return true;
    }
    void put_ink(const Ink& o, const SkPaint& p) {
        u(o.kind);
        if (o.kind == 0) return;
        if (o.kind == 3) { u(o.tile); return; }
        if (o.kind == 2) {
            auto* i = static_cast<const SkImageShader*>(o.s);
            u(image(o.image.get()));
            u(static_cast<uint32_t>(i->tileModeX())); u(static_cast<uint32_t>(i->tileModeY()));
            u(sampled(i->sampling()));
            mat(o.m);
            return;
        }
        auto* g = static_cast<const SkGradientBaseShader*>(o.s);
        SkShaderBase::GradientInfo info;
        auto kind = g->asGradient(&info, nullptr);
        mat(o.m);
        u(static_cast<uint32_t>(g->getTileMode()));
        u(g->interpolateInPremul());
        u(static_cast<uint32_t>(g->interpolation().fColorSpace));
        u(static_cast<uint32_t>(g->interpolation().fHueMethod));
        SkPoint a = info.fPoint[0], b = info.fPoint[1];
        switch (kind) {
            case SkShaderBase::GradientType::kLinear: u(0); pt(a); pt(b); f(0); f(0); break;
            case SkShaderBase::GradientType::kRadial: u(1); pt(a); f(info.fRadius[0]); pt(a); f(0); break;
            case SkShaderBase::GradientType::kConical: u(1); pt(b); f(info.fRadius[1]); pt(a); f(info.fRadius[0]); break;
            default: {
                float start = -b.y() / b.x() * 360;
                u(2); pt(a); f(start); f(start + 360 / b.x()); f(0); f(0);
            }
        }
        // Not the ends Skia added itself: the way to those goes round no hues.
        size_t from = g->firstStopIsImplicit() ? 1 : 0, to = g->getColorCount() - (g->lastStopIsImplicit() ? 1 : 0);
        u(static_cast<uint32_t>(to - from));
        for (size_t i = from; i < to; i++) {
            SkColor4f c = g->colors()[i];
            if (p.getColorFilter()) c = p.getColorFilter()->filterColor4f(c, sk_srgb_singleton(), sk_srgb_singleton());
            f(g->getPos(i)); f(c.fR); f(c.fG); f(c.fB); f(c.fA);
        }
    }
    // As `sampling` in nk_skia.cpp counts them.
    static uint32_t sampled(const SkSamplingOptions& s) {
        if (s.useCubic) return 3;
        if (s.isAniso() || s.mipmap == SkMipmapMode::kLinear) return 2;
        return s.mipmap == SkMipmapMode::kNearest ? 4 : s.filter == SkFilterMode::kNearest ? 0 : 1;
    }
    // Whether the paint can be said in numbers at all.
    bool plain(const SkPaint& p) {
        if (p.getImageFilter() || !p.asBlendMode()) return false;
        if (this->getTotalMatrix().hasPerspective() && p.getShader()) return false;
        SkMaskFilterBase::BlurRec b;
        if (p.getMaskFilter() && (!as_MFB(p.getMaskFilter())->asABlur(&b) || b.fStyle != kNormal_SkBlurStyle || p.getShader())) return false;
        if (p.getPathEffect() && !as_PEB(p.getPathEffect())->asADash()) return false;
        return true;
    }
    void put_paint(const SkPaint& p, const Ink& ink) {
        f(ink.color.fR); f(ink.color.fG); f(ink.color.fB); f(ink.color.fA);
        u(p.getStyle() | !p.isAntiAlias() << 2 | p.isDither() << 3); f(p.getStrokeWidth()); f(p.getStrokeMiter()); u(p.getStrokeCap()); u(p.getStrokeJoin());
        u(static_cast<uint32_t>(p.getBlendMode_or(SkBlendMode::kSrcOver)));
        SkMaskFilterBase::BlurRec b{0, kNormal_SkBlurStyle};
        if (p.getMaskFilter()) as_MFB(p.getMaskFilter())->asABlur(&b);
        f(b.fSigma);
        auto d = p.getPathEffect() ? as_PEB(p.getPathEffect())->asADash() : std::nullopt;
        u(d ? static_cast<uint32_t>(d->fIntervals.size()) : 0);
        if (d) {
            for (float v : d->fIntervals) f(v);
            f(d->fPhase);
        }
        put_ink(ink, p);
    }

    // What `draw` draws within `r` (local px) has to become pixels.
    template <typename D> void pixels(const SkRect* r, const SkPaint* p, D draw) {
        SkIRect clip = this->getDeviceClipBounds();
        if (clip.isEmpty()) return;
        SkRect out = SkRect::Make(clip);
        if (r && !this->getTotalMatrix().hasPerspective()) {
            SkRect room = *r;
            if (!p || p->canComputeFastBounds()) {
                if (p) { SkRect s; room = p->computeFastBounds(*r, &s); }
                this->getTotalMatrix().mapRect(&room);
                if (!out.intersect(room)) return;
            }
        }
        SkPictureRecorder rec;
        SkCanvas* c = rec.beginRecording(out);
        c->concat(this->getTotalMatrix());
        SkPaint q = p ? *p : SkPaint();
        int blend = static_cast<int>(q.getBlendMode_or(SkBlendMode::kSrcOver));
        q.setBlendMode(SkBlendMode::kSrcOver);
        draw(c, q);
        put_pixels(rec.finishRecordingAsPicture(), out, blend);
    }
    void put_pixels(sk_sp<SkPicture> pic, const SkRect& out, int blend) {
        size_t at = begin(T_RASTER);
        u(static_cast<uint32_t>(t->pictures.size()));
        box(out);
        u(blend);
        end(at);
        t->pictures.push_back(std::move(pic));
    }

    // ---- state

    void willSave() override {
        this->INHERITED::willSave();
        if (sub) { sub->save(); sub_depth++; return; }
        begin(T_SAVE);
        last.push_back(last.back());
    }
    void willRestore() override {
        this->INHERITED::willRestore();
        if (sub) {
            sub->restore();
            if (--sub_depth > 0) return;
            sub = nullptr;
            auto pic = recorder->finishRecordingAsPicture();
            recorder.reset();
            // The clip is the one from before the layer: the tape is still there.
            put_pixels(std::move(pic), sub_box, sub_blend);
            begin(T_RESTORE);
            last.pop_back();
            return;
        }
        begin(T_RESTORE);
        if (last.size() > 1) last.pop_back();
    }
    SaveLayerStrategy getSaveLayerStrategy(const SaveLayerRec& rec) override {
        if (sub) {
            sub->saveLayer(rec);
            sub_depth++;
            return this->INHERITED::getSaveLayerStrategy(rec);
        }
        SkPaint p = rec.fPaint ? *rec.fPaint : SkPaint();
        int blend = static_cast<int>(p.getBlendMode_or(SkBlendMode::kSrcOver));
        SkColorFilter* cf = p.getColorFilter();
        bool luma = false;
        if (cf) {
            // Only the luminance filter turns white into black and lets nothing of black through.
            SkColor4f w = cf->filterColor4f({1, 1, 1, 1}, sk_srgb_singleton(), sk_srgb_singleton());
            SkColor4f k = cf->filterColor4f({0, 0, 0, 1}, sk_srgb_singleton(), sk_srgb_singleton());
            SkColor4f h = cf->filterColor4f({0.5f, 0.5f, 0.5f, 1}, sk_srgb_singleton(), sk_srgb_singleton());
            luma = w.fA > 0.99f && w.fR < 0.01f && w.fG < 0.01f && w.fB < 0.01f && k.fA < 0.01f && std::abs(h.fA - 0.5f) < 0.02f;
        }
        SkRect dev = SkRect::Make(this->getDeviceClipBounds());
        sync_matrix();
        begin(T_SAVE);
        last.push_back(last.back());
        if (p.getImageFilter() || (cf && !luma) || !p.asBlendMode()) {
            sub_box = dev;
            if (rec.fBounds && !this->getTotalMatrix().hasPerspective() && (!p.getImageFilter() || p.canComputeFastBounds())) {
                SkRect s, r = p.getImageFilter() ? p.computeFastBounds(*rec.fBounds, &s) : *rec.fBounds;
                this->getTotalMatrix().mapRect(&r);
                if (!sub_box.intersect(r)) sub_box = SkRect::MakeEmpty();
            }
            sub_blend = blend;
            p.setBlendMode(SkBlendMode::kSrcOver);
            recorder = std::make_unique<SkPictureRecorder>();
            sub = recorder->beginRecording(SkRect::Make(this->getBaseLayerSize()).makeOutset(4000, 4000));
            sub->concat(this->getTotalMatrix());
            sub->saveLayer(SaveLayerRec(rec.fBounds, &p, nullptr, 0));
            sub_depth = 1;
            return this->INHERITED::getSaveLayerStrategy(rec);
        }
        size_t at = begin(T_LAYER);
        u(rec.fBounds != nullptr && !this->getTotalMatrix().hasPerspective());
        box(rec.fBounds ? *rec.fBounds : SkRect::MakeEmpty());
        f(p.getAlphaf());
        u(blend);
        u(luma);
        end(at);
        if (rec.fBackdrop && outer) {
            if (rec.fBounds) {
                SkRect r = this->getTotalMatrix().mapRect(*rec.fBounds);
                if (!dev.intersect(r)) dev = SkRect::MakeEmpty();
            }
            at = begin(T_BACKDROP);
            u(static_cast<uint32_t>(t->backdrops.size()));
            box(dev);
            end(at);
            t->backdrops.push_back({t->op, sk_ref_sp(const_cast<SkImageFilter*>(rec.fBackdrop)), this->getTotalMatrix(), dev});
        }
        return this->INHERITED::getSaveLayerStrategy(rec);
    }
    void didConcat44(const SkM44& m) override { if (sub) sub->concat(m); }
    void didSetM44(const SkM44& m) override { if (sub) sub->setMatrix(m); }
    void didTranslate(SkScalar x, SkScalar y) override { if (sub) sub->translate(x, y); }
    void didScale(SkScalar x, SkScalar y) override { if (sub) sub->scale(x, y); }

    void clip(const SkPath& p, SkClipOp op, ClipEdgeStyle edge) {
        if (sub) { sub->clipPath(p, op, edge == kSoft_ClipEdgeStyle); return; }
        SkMatrix m = this->getTotalMatrix();
        bool flat = m.hasPerspective();
        if (!flat) sync_matrix();
        size_t at = begin(T_CLIP);
        u((op == SkClipOp::kDifference) | (edge != kSoft_ClipEdgeStyle) << 1);
        u(flat);
        path(flat ? p.makeTransform(m) : p);
        end(at);
    }
    void onClipRect(const SkRect& r, SkClipOp op, ClipEdgeStyle e) override {
        clip(SkPath::Rect(r), op, e);
        this->INHERITED::onClipRect(r, op, e);
    }
    void onClipRRect(const SkRRect& r, SkClipOp op, ClipEdgeStyle e) override {
        clip(SkPath::RRect(r), op, e);
        this->INHERITED::onClipRRect(r, op, e);
    }
    void onClipPath(const SkPath& p, SkClipOp op, ClipEdgeStyle e) override {
        clip(p, op, e);
        this->INHERITED::onClipPath(p, op, e);
    }

    // ---- drawing

    // Ready to write a drawing call with that paint; false when it is done another way.
    bool ready(const SkPaint& p, Ink* ink) {
        if (!plain(p) || !ink_of(p, ink)) return false;
        sync_matrix();
        return true;
    }
    void onDrawPaint(const SkPaint& p) override {
        if (sub) { sub->drawPaint(p); return; }
        Ink ink;
        if (!ready(p, &ink)) { pixels(nullptr, &p, [&](SkCanvas* c, const SkPaint& q) { c->drawPaint(q); }); return; }
        if (ink.nothing) return;
        size_t at = begin(T_PAINT);
        put_paint(p, ink);
        end(at);
    }
    void onDrawBehind(const SkPaint& p) override { onDrawPaint(p); }
    // A shape: under perspective its outline is worked out here.
    template <typename N, typename D> void shape(uint32_t op, const SkRect& r, const SkPaint& p, N numbers, D draw, const SkPath& whole) {
        Ink ink;
        SkMatrix m = this->getTotalMatrix();
        if (m.hasPerspective() && plain(p)) {
            if (!ink_of(p, &ink) || ink.kind) { pixels(&r, &p, draw); return; }
            SkPath q = p.getStyle() == SkPaint::kFill_Style && !p.getPathEffect() ? whole : skpathutils::FillPathWithPaint(whole, p);
            SkPaint flat = p;
            flat.setStyle(SkPaint::kFill_Style);
            flat.setPathEffect(nullptr);
            if (p.getMaskFilter()) {
                SkMaskFilterBase::BlurRec b{0, kNormal_SkBlurStyle};
                as_MFB(p.getMaskFilter())->asABlur(&b);
                flat.setMaskFilter(SkMaskFilter::MakeBlur(b.fStyle, m.mapRadius(b.fSigma), true));
            }
            begin(T_SAVE);
            size_t at = begin(T_MATRIX);
            mat(SkMatrix::I());
            end(at);
            at = begin(T_PATH);
            put_paint(flat, ink);
            path(q.makeTransform(m));
            end(at);
            begin(T_RESTORE);
            return;
        }
        if (!ready(p, &ink)) { pixels(&r, &p, draw); return; }
        if (ink.nothing) return;
        size_t at = begin(op);
        put_paint(p, ink);
        numbers();
        end(at);
    }
    void onDrawRect(const SkRect& r, const SkPaint& p) override {
        if (sub) { sub->drawRect(r, p); return; }
        shape(T_RECT, r, p, [&] { box(r); }, [&](SkCanvas* c, const SkPaint& q) { c->drawRect(r, q); }, SkPath::Rect(r));
    }
    void onDrawRRect(const SkRRect& r, const SkPaint& p) override {
        if (sub) { sub->drawRRect(r, p); return; }
        shape(T_RRECT, r.rect(), p, [&] { rrect(r); }, [&](SkCanvas* c, const SkPaint& q) { c->drawRRect(r, q); }, SkPath::RRect(r));
    }
    void onDrawDRRect(const SkRRect& o, const SkRRect& i, const SkPaint& p) override {
        if (sub) { sub->drawDRRect(o, i, p); return; }
        SkPathBuilder b;
        b.addRRect(o);
        b.addRRect(i);
        b.setFillType(SkPathFillType::kEvenOdd);
        shape(T_DRRECT, o.rect(), p, [&] { rrect(o); rrect(i); }, [&](SkCanvas* c, const SkPaint& q) { c->drawDRRect(o, i, q); }, b.detach());
    }
    void onDrawPath(const SkPath& s, const SkPaint& p) override {
        if (sub) { sub->drawPath(s, p); return; }
        SkRect r = s.getBounds();
        shape(T_PATH, r, p, [&] { path(s); }, [&](SkCanvas* c, const SkPaint& q) { c->drawPath(s, q); }, s);
    }
    void onDrawOval(const SkRect& r, const SkPaint& p) override { onDrawPath(SkPath::Oval(r), p); }
    void onDrawArc(const SkRect& r, SkScalar a, SkScalar s, bool center, const SkPaint& p) override {
        SkPathBuilder b;
        if (center) b.moveTo(r.center());
        b.arcTo(r, a, s, !center);
        if (center) b.close();
        onDrawPath(b.detach(), p);
    }
    void onDrawRegion(const SkRegion& r, const SkPaint& p) override { onDrawPath(r.getBoundaryPath(), p); }
    void onDrawPoints(PointMode mode, size_t n, const SkPoint q[], const SkPaint& p) override {
        if (sub) { sub->drawPoints(mode, {q, n}, p); return; }
        SkPathBuilder b;
        SkPaint pen = p;
        if (mode == kPoints_PointMode) {
            float w = p.getStrokeWidth() / 2;
            for (size_t i = 0; i < n; i++) {
                SkRect dot = SkRect::MakeLTRB(q[i].x() - w, q[i].y() - w, q[i].x() + w, q[i].y() + w);
                if (p.getStrokeCap() == SkPaint::kRound_Cap) b.addOval(dot); else b.addRect(dot);
            }
            pen.setStyle(SkPaint::kFill_Style);
        } else {
            for (size_t i = 0; i < n; i++) {
                if (i == 0 || (mode == kLines_PointMode && i % 2 == 0)) b.moveTo(q[i]); else b.lineTo(q[i]);
            }
            pen.setStyle(SkPaint::kStroke_Style);
        }
        onDrawPath(b.detach(), pen);
    }

    void put_image(const SkImage* i, const SkRect& src, const SkRect& dst, const SkSamplingOptions& s, const SkPaint* p, SrcRectConstraint k) {
        if (sub) { sub->drawImageRect(i, src, dst, s, p, k); return; }
        SkPaint q = p ? *p : SkPaint();
        q.setShader(nullptr);
        q.setStyle(SkPaint::kFill_Style);
        sk_sp<SkImage> img = sk_ref_sp(const_cast<SkImage*>(i));
        if (this->getTotalMatrix().hasPerspective() || !plain(q) || i->isAlphaOnly()) {
            pixels(&dst, &q, [&](SkCanvas* c, const SkPaint& r) { c->drawImageRect(i, src, dst, s, &r, k); });
            return;
        }
        if (q.getColorFilter()) {
            img = tinted(i, q.getColorFilter());
            q.setColorFilter(nullptr);
            if (!img) return;
        }
        sync_matrix();
        size_t at = begin(T_IMAGE);
        u(image(img.get()));
        box(src); box(dst);
        u(sampled(s) | (k == SkCanvas::kStrict_SrcRectConstraint) << 3);
        f(q.getAlphaf());
        u(static_cast<uint32_t>(q.getBlendMode_or(SkBlendMode::kSrcOver)));
        end(at);
    }
    void onDrawImage2(const SkImage* i, SkScalar x, SkScalar y, const SkSamplingOptions& s, const SkPaint* p) override {
        put_image(i, SkRect::Make(i->bounds()), SkRect::MakeXYWH(x, y, i->width(), i->height()), s, p, kFast_SrcRectConstraint);
    }
    void onDrawImageRect2(const SkImage* i, const SkRect& src, const SkRect& dst, const SkSamplingOptions& s, const SkPaint* p,
                          SrcRectConstraint k) override {
        put_image(i, src, dst, s, p, k);
    }
    void onDrawImageLattice2(const SkImage* i, const Lattice& l, const SkRect& dst, SkFilterMode m, const SkPaint* p) override {
        if (sub) { sub->drawImageLattice(i, l, dst, m, p); return; }
        pixels(&dst, p, [&](SkCanvas* c, const SkPaint& q) { c->drawImageLattice(i, l, dst, m, &q); });
    }

    void onDrawTextBlob(const SkTextBlob* b, SkScalar x, SkScalar y, const SkPaint& p) override {
        std::string text;
        text.swap(note);
        if (sub) sub->drawTextBlob(b, x, y, p);
        for (SkTextBlobRunIterator it(b); !it.done(); it.next()) {
            uint32_t n = it.glyphCount();
            if (n == 0) continue;
            const SkFont& font = it.font();
            std::vector<SkPoint> at(n);
            auto kind = it.positioning();
            bool turned = false;
            if (kind == SkTextBlobRunIterator::kFull_Positioning) memcpy(at.data(), it.points(), n * sizeof(SkPoint));
            else if (kind == SkTextBlobRunIterator::kHorizontal_Positioning) for (uint32_t i = 0; i < n; i++) at[i] = {it.pos()[i], 0};
            else if (kind == SkTextBlobRunIterator::kDefault_Positioning) font.getPos({it.glyphs(), n}, {at.data(), n}, {0, 0});
            else turned = true;
            SkPoint o = {x + it.offset().x(), y + it.offset().y()};
            if (sub) {
                if (!turned) put_hidden(it, at, o, p, text);
                continue;
            }
            Ink ink;
            if (turned || this->getTotalMatrix().hasPerspective() || p.getMaskFilter() ||
                (p.getPathEffect() && !as_PEB(p.getPathEffect())->asADash())) {
                if (!turned) {
                    // As shapes: a blur or a picture frame has no use for letters.
                    SkPathBuilder all;
                    // Emoji have no shape: they become pixels.
                    std::vector<SkGlyphID> ids;
                    std::vector<SkPoint> spots;
                    SkRect room = SkRect::MakeEmpty();
                    for (uint32_t i = 0; i < n; i++) {
                        SkGlyphID id = it.glyphs()[i];
                        if (auto g = font.getPath(id)) { all.addPath(g->makeOffset(at[i].x() + o.x(), at[i].y() + o.y())); continue; }
                        SkRect r = font.getBounds(id, nullptr);
                        if (r.isEmpty()) continue;
                        room.join(r.makeOffset(at[i].x() + o.x(), at[i].y() + o.y()));
                        ids.push_back(id);
                        spots.push_back(at[i]);
                    }
                    onDrawPath(all.detach(), p);
                    put_hidden(it, at, o, p, text);
                    if (!ids.empty()) pixels(&room, &p, [&](SkCanvas* c, const SkPaint& q) {
                        c->drawGlyphs({ids.data(), ids.size()}, {spots.data(), spots.size()}, o, font, q);
                    });
                } else {
                    SkRect r = b->bounds().makeOffset(x, y);
                    pixels(&r, &p, [&](SkCanvas* c, const SkPaint& q) { c->drawTextBlob(b, x, y, q); });
                    return;
                }
                continue;
            }
            if (!ready(p, &ink)) {
                SkRect r = b->bounds().makeOffset(x, y);
                pixels(&r, &p, [&](SkCanvas* c, const SkPaint& q) { c->drawTextBlob(b, x, y, q); });
                return;
            }
            if (ink.nothing) continue;
            // Without a colour it is only there to be copied.
            put_glyphs(it, at, o, p, ink, text, p.getAlpha() == 0 && !p.getShader());
        }
    }
    void put_glyphs(const SkTextBlobRunIterator& it, const std::vector<SkPoint>& at, SkPoint o, const SkPaint& p, const Ink& ink, const std::string& text, bool hidden) {
        const SkFont& font = it.font();
        uint32_t n = it.glyphCount();
        auto face = reinterpret_cast<uint64_t>(intern(sk_ref_sp(font.getTypeface())));
        size_t w = begin(T_GLYPHS);
        put_paint(p, ink);
        u(static_cast<uint32_t>(face)); u(static_cast<uint32_t>(face >> 32));
        f(font.getSize()); f(font.getScaleX()); f(font.getSkewX()); 
        u(font.isEmbolden() | hidden << 1 | static_cast<uint32_t>(font.getEdging()) << 2 | static_cast<uint32_t>(font.getHinting()) << 4 |
          font.isSubpixel() << 6 | font.isLinearMetrics() << 7 | font.isBaselineSnap() << 8);
        pt(o);
        u(n);
        for (uint32_t i = 0; i < n; i++) u(it.glyphs()[i]);
        for (auto q : at) pt(q);
        // How many bytes of text, then where in it each glyph comes from.
        uint32_t bytes = 0;
        if (text.size() >= 4 + n * 4) memcpy(&bytes, text.data(), 4);
        if (bytes && text.size() == 4 + n * 4 + bytes) {
            u(bytes);
            size_t from = t->words.size();
            t->words.resize(from + n + (bytes + 3) / 4);
            memcpy(&t->words[from], text.data() + 4, n * 4 + bytes);
        } else {
            u(0);
        }
        end(w);
    }
    // Text drawn as shapes or pixels can still be found and copied: it is there a second time, unseen.
    void put_hidden(const SkTextBlobRunIterator& it, const std::vector<SkPoint>& at, SkPoint o, const SkPaint& p, const std::string& text) {
        if (text.empty() || p.getMaskFilter() || p.getAlpha() == 0) return;
        SkMatrix m = this->getTotalMatrix();
        if (m.hasPerspective()) {
            // The flat matrix that agrees with it at both ends of the line and one line up.
            float w = std::max(at.back().x() - at[0].x(), it.font().getSize()), h = it.font().getSize();
            SkPoint q[3] = {o + at[0], o + at[0] + SkPoint{w, 0}, o + at[0] - SkPoint{0, h}}, r[3];
            m.mapPoints({r, 3}, {q, 3});
            SkVector x = (r[1] - r[0]) * (1 / w), y = (r[0] - r[2]) * (1 / h);
            // Much taller than wide, two equal letters are one that was drawn twice, to some readers.
            if (y.length() > x.length() * 2) y *= x.length() * 2 / y.length();
            m = SkMatrix::MakeAll(x.x(), y.x(), r[0].x() - x.x() * q[0].x() - y.x() * q[0].y(), x.y(), y.y(), r[0].y() - x.y() * q[0].x() - y.y() * q[0].y(), 0, 0, 1);
        }
        if (!m.isFinite()) return;
        begin(T_SAVE);
        size_t w = begin(T_MATRIX);
        mat(m);
        end(w);
        SkPaint plain;
        Ink ink;
        if (ink_of(plain, &ink)) put_glyphs(it, at, o, plain, ink, text, true);
        begin(T_RESTORE);
    }

    void onDrawAnnotation(const SkRect& r, const char key[], SkData* value) override {
        if (!value) return;
        if (!strcmp(key, "nk.text")) {
            note.assign(static_cast<const char*>(value->data()), value->size());
        } else if (!strcmp(key, SkAnnotationKeys::URL_Key())) {
            if (!sub) sync_matrix();
            // Under a filter the matrix is not on the tape: the corners are.
            SkRect q = sub || this->getTotalMatrix().hasPerspective() ? this->getTotalMatrix().mapRect(r) : r;
            size_t n = strnlen(static_cast<const char*>(value->data()), value->size());
            size_t at = begin(T_URL);
            u(sub || this->getTotalMatrix().hasPerspective());
            box(q);
            u(static_cast<uint32_t>(n));
            size_t from = t->words.size();
            t->words.resize(from + (n + 3) / 4);
            memcpy(&t->words[from], value->data(), n);
            end(at);
        }
    }
    void onDrawPicture(const SkPicture* p, const SkMatrix* m, const SkPaint* paint) override {
        if (sub) { sub->drawPicture(p, m, paint); return; }
        SkAutoCanvasRestore keep(this, false);
        if (paint) this->saveLayer(nullptr, paint); else this->save();
        if (m) this->concat(*m);
        bool was = outer;
        outer = false;
        p->playback(this);
        outer = was;
        this->restore();
    }
    // Nothing in Napkin calls the rest.

    using INHERITED = SkNoDrawCanvas;
};

namespace {
struct Counting : SkPicture::AbortCallback {
    explicit Counting(int* n) : n(n) {}
    bool abort() override { ++*n; return false; }
    int* n;
};
// Stops before the operation with the backdrop, while the layers it is in are still open: a backdrop
// is what the innermost of them has so far, not the page behind it.
struct Until : SkPicture::AbortCallback {
    Until(const NkBackdrop& b, SkCanvas* c) : b(b), left(b.before), c(c), base(c->getLocalToDevice()) {}
    bool abort() override {
        if (left-- > 0) return false;
        if (done) return true;
        done = true;
        SkAutoCanvasRestore keep(c, true);
        c->setMatrix(base);
        c->clipRect(b.bounds);
        c->concat(b.m);
        c->saveLayer(SkCanvas::SaveLayerRec(nullptr, nullptr, b.filter.get(), 0));
        c->restore();
        SkImageInfo info;
        size_t row;
        SkIPoint at;
        void* px = c->accessTopLayerPixels(&info, &row, &at);
        SkISize size = c->getBaseLayerSize();
        if (!px || !seen.tryAllocN32Pixels(size.width(), size.height())) return true;
        seen.eraseColor(SK_ColorTRANSPARENT);
        seen.writePixels(SkPixmap(info, px, row), at.x(), at.y());
        return true;
    }
    const NkBackdrop& b;
    int left;
    SkCanvas* c;
    SkM44 base;
    bool done = false;
    SkBitmap seen;
};
}  // namespace

NK NkTape* nk_tape_new(SkPicture* p, float w, float h) {
    auto* t = new NkTape();
    t->source = sk_ref_sp(p);
    TapeCanvas c(t, SkRect::MakeWH(w, h).roundOut(), true);
    Counting count(&t->op);
    p->playback(&c, &count);
    c.restoreToCount(1);
    return t;
}
NK int64_t nk_tape_words(NkTape* t) {
    int64_t n = give(t->words.data(), t->words.size() * 4);
    std::vector<uint32_t>().swap(t->words);
    return n;
}
NK SkImage* nk_tape_image(NkTape* t, uint32_t i) { return i < t->images.size() ? t->images[i].get() : nullptr; }
NK SkPicture* nk_tape_picture(NkTape* t, uint32_t i) { return i < t->pictures.size() ? t->pictures[i].get() : nullptr; }
// What is on the page before a layer with a backdrop, seen through its filter.
NK void nk_tape_backdrop(NkTape* t, uint32_t i, SkCanvas* c) {
    if (i >= t->backdrops.size()) return;
    const NkBackdrop& b = t->backdrops[i];
    c->clear(SK_ColorWHITE);
    Until until(b, c);
    t->source->playback(c, &until);
    if (!until.done || until.seen.isNull()) return;
    SkAutoCanvasRestore keep(c, true);
    c->resetMatrix();
    c->clear(SK_ColorTRANSPARENT);
    c->writePixels(until.seen, 0, 0);
}
NK void nk_tape_free(NkTape* t) { delete t; }

// The bytes of an image as it came: a JPEG file. -1 when it is not one, or needs converting.
NK int64_t nk_image_jpeg(SkImage* i) {
    sk_sp<const SkData> d = i->refEncodedData();
    if (!d || d->size() < 4 || d->bytes()[0] != 0xff || d->bytes()[1] != 0xd8) return -1;
    auto codec = SkCodec::MakeFromData(sk_ref_sp(const_cast<SkData*>(d.get())));
    if (!codec || codec->getOrigin() != kTopLeft_SkEncodedOrigin) return -1;
    return give(d.get());
}
NK int32_t nk_image_opaque(SkImage* i) { return i->isOpaque(); }

// Says what characters the next `nk_draw_glyphs` stands for: `at` is where in `t` each glyph begins.
NK void nk_note_text(SkCanvas* c, const uint8_t* t, size_t n, const uint32_t* at, size_t count) {
    std::string s(4 + count * 4 + n, 0);
    uint32_t bytes = static_cast<uint32_t>(n);
    memcpy(&s[0], &bytes, 4);
    memcpy(&s[4], at, count * 4);
    memcpy(&s[4 + count * 4], t, n);
    auto d = SkData::MakeWithCopy(s.data(), s.size());
    c->drawAnnotation(SkRect::MakeEmpty(), "nk.text", d.get());
}
NK int64_t nk_face_name(Face* f) {
    SkString s;
    f->tf()->getPostScriptName(&s);
    return give(s.c_str(), s.size());
}
NK size_t nk_face_table_size(Face* f, uint32_t tag) { return f->tf()->getTableSize(tag); }
