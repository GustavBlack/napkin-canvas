// Answers a file of cases with HarfBuzz itself, a line for a line, in the form `otcmp cases` uses:
//   clang++ -std=c++17 -O2 -I HARFBUZZ/src native/hb.cc ../sk/lib/libskia.a ... -o hb && ./hb CASES
// A case: S, path, index, axes, direction, script, language, flags, cluster level, size, features, text, start, end;
// axes are in 1/65536. G in place of S asks for the direction and script HarfBuzz guesses.
// Or E, path, index, axes for the bounds of every glyph. Tabs between; text is hexadecimal UTF-8.
#include <hb-ot.h>
#include <hb.h>

#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <map>
#include <string>
#include <vector>

static std::vector<std::string> split(const std::string& s, char c) {
    std::vector<std::string> out;
    size_t i = 0;
    while (true) {
        size_t j = s.find(c, i);
        out.push_back(s.substr(i, j == std::string::npos ? j : j - i));
        if (j == std::string::npos) return out;
        i = j + 1;
    }
}
static hb_tag_t tag(const std::string& s) { return hb_tag_from_string(s.data(), (int)s.size()); }

static hb_font_t* font_of(const std::string& path, const std::string& index, const std::string& axes) {
    static std::map<std::string, hb_face_t*> faces;
    static std::map<std::string, hb_font_t*> fonts;
    std::string key = path + "|" + index, full = key + "|" + axes;
    auto it = fonts.find(full);
    if (it != fonts.end()) return it->second;
    if (!faces.count(key)) {
        hb_blob_t* b = hb_blob_create_from_file(path.c_str());
        faces[key] = hb_face_create(b, atoi(index.c_str()));
        hb_blob_destroy(b);
    }
    hb_face_t* face = faces[key];
    hb_font_t* font = hb_font_create(face);
    unsigned upem = hb_face_get_upem(face);
    // Skia, and so `ot`, reads the size of the em from `bhed` in fonts of nothing but pictures.
    hb_blob_t* bhed = hb_face_reference_table(face, HB_TAG('b', 'h', 'e', 'd'));
    if (hb_blob_get_length(bhed) >= 20) {
        const char* d = hb_blob_get_data(bhed, nullptr);
        hb_face_set_upem(face, upem = (uint8_t)d[18] << 8 | (uint8_t)d[19]);
    }
    hb_blob_destroy(bhed);
    hb_font_set_scale(font, upem, upem);
    hb_ot_font_set_funcs(font);
    std::vector<hb_variation_t> v;
    if (!axes.empty())
        for (auto& a : split(axes, ',')) v.push_back({tag(a.substr(0, 4)), atoi(a.c_str() + 5) / 65536.0f});
    if (!v.empty()) hb_font_set_variations(font, v.data(), v.size());
    return fonts[full] = font;
}

struct Show {
    std::string out;
    std::vector<bool> shown;
    void num(float v) {
        double k = floor(fabs(v * 100.0) + 0.5) / 100.0 * (v < 0 ? -1 : 1);
        char b[64];
        snprintf(b, sizeof b, "%.2f", k == 0 ? 0 : k);
        std::string s = b;
        while (s.back() == '0') s.pop_back();
        if (s.back() == '.') s.pop_back();
        out += " " + s;
    }
    void color(hb_color_t c, hb_bool_t text) {
        unsigned v = (unsigned)hb_color_get_alpha(c) << 24 | hb_color_get_red(c) << 16 | hb_color_get_green(c) << 8 | hb_color_get_blue(c);
        out += std::to_string(v) + "," + (text ? "true" : "false");
    }
    void line(char kind, hb_color_line_t* l, std::vector<float> v) {
        out += kind + std::to_string((int)hb_color_line_get_extend(l));
        for (float x : v) num(x);
        unsigned n = hb_color_line_get_color_stops(l, 0, nullptr, nullptr);
        std::vector<hb_color_stop_t> s(n);
        hb_color_line_get_color_stops(l, 0, &n, s.data());
        for (unsigned i = 0; i < n; i++) { out += ";"; color(s[i].color, s[i].is_foreground); num(s[i].offset); }
        out += "|";
    }
};
#define SHOW Show& s = *(Show*)data
static hb_paint_funcs_t* show_funcs() {
    hb_paint_funcs_t* f = hb_paint_funcs_create();
    hb_paint_funcs_set_push_transform_func(f, [](hb_paint_funcs_t*, void* data, float a, float b, float c, float d, float e, float g, void*) {
        SHOW; bool real = a != 1 || b != 0 || c != 0 || d != 1 || e != 0 || g != 0;
        s.shown.push_back(real);
        if (real) { s.out += "T"; for (float v : {a, b, c, d, e, g}) s.num(v); s.out += "|"; }
    }, nullptr, nullptr);
    hb_paint_funcs_set_pop_transform_func(f, [](hb_paint_funcs_t*, void* data, void*) { SHOW; if (s.shown.back()) s.out += "t|"; s.shown.pop_back(); }, nullptr, nullptr);
    hb_paint_funcs_set_push_clip_glyph_func(f, [](hb_paint_funcs_t*, void* data, hb_codepoint_t g, hb_font_t*, void*) { SHOW; s.out += "G" + std::to_string(g) + "|"; }, nullptr, nullptr);
    hb_paint_funcs_set_push_clip_rectangle_func(f, [](hb_paint_funcs_t*, void* data, float a, float b, float c, float d, void*) { SHOW; s.out += "R"; for (float v : {a, b, c, d}) s.num(v); s.out += "|"; }, nullptr, nullptr);
    hb_paint_funcs_set_pop_clip_func(f, [](hb_paint_funcs_t*, void* data, void*) { SHOW; s.out += "c|"; }, nullptr, nullptr);
    hb_paint_funcs_set_color_func(f, [](hb_paint_funcs_t*, void* data, hb_bool_t t, hb_color_t c, void*) { SHOW; s.out += "F"; s.color(c, t); s.out += "|"; }, nullptr, nullptr);
    hb_paint_funcs_set_fill_glyph_func(f, [](hb_paint_funcs_t*, void* data, hb_codepoint_t g, hb_font_t*, hb_bool_t t, hb_color_t c, void*) { SHOW; s.out += "f" + std::to_string(g) + ","; s.color(c, t); s.out += "|"; }, nullptr, nullptr);
    hb_paint_funcs_set_linear_gradient_func(f, [](hb_paint_funcs_t*, void* data, hb_color_line_t* l, float a, float b, float c, float d, float e, float g, void*) { SHOW; s.line('L', l, {a, b, c, d, e, g}); }, nullptr, nullptr);
    hb_paint_funcs_set_radial_gradient_func(f, [](hb_paint_funcs_t*, void* data, hb_color_line_t* l, float a, float b, float c, float d, float e, float g, void*) { SHOW; s.line('O', l, {a, b, c, d, e, g}); }, nullptr, nullptr);
    hb_paint_funcs_set_sweep_gradient_func(f, [](hb_paint_funcs_t*, void* data, hb_color_line_t* l, float a, float b, float c, float d, void*) { SHOW; s.line('S', l, {a, b, c, d}); }, nullptr, nullptr);
    hb_paint_funcs_set_push_group_func(f, [](hb_paint_funcs_t*, void* data, void*) { SHOW; s.out += "[|"; }, nullptr, nullptr);
    hb_paint_funcs_set_pop_group_func(f, [](hb_paint_funcs_t*, void* data, hb_paint_composite_mode_t m, void*) { SHOW; s.out += "]" + std::to_string((int)m) + "|"; }, nullptr, nullptr);
    return f;
}

int main(int argc, char** argv) {
    std::ifstream in(argv[1]);
    std::string line;
    while (std::getline(in, line)) {
        auto a = split(line, '\t');
        hb_font_t* font = font_of(a[1], a[2], a[3]);
        if (a[0] == "E") {
            unsigned n = hb_face_get_glyph_count(hb_font_get_face(font));
            for (unsigned g = 0; g < n; g++) {
                hb_glyph_extents_t e;
                if (hb_font_get_glyph_extents(font, g, &e)) printf("%u:%d,%d,%d,%d ", g, e.x_bearing, e.y_bearing, e.width, e.height);
                else printf("%u:- ", g);
            }
            printf("\n");
            continue;
        }
        if (a[0] == "P") {
            static hb_paint_funcs_t* funcs = show_funcs();
            hb_face_t* face = hb_font_get_face(font);
            unsigned n = hb_face_get_glyph_count(face);
            bool colr = hb_ot_color_has_layers(face) || hb_ot_color_has_paint(face);
            std::string all;
            for (unsigned g = 0; g < n; g++) {
                hb_blob_t* svg = hb_ot_color_glyph_reference_svg(face, g);
                if (hb_blob_get_length(svg)) all += std::to_string(g) + ":svg" + std::to_string(hb_blob_get_length(svg)) + " ";
                hb_blob_destroy(svg);
                if (!colr || !(hb_ot_color_glyph_has_paint(face, g) || hb_ot_color_glyph_get_layers(face, g, 0, nullptr, nullptr))) continue;
                Show s;
                hb_font_paint_glyph(font, g, funcs, &s, atoi(a[4].c_str()), HB_COLOR(0x33, 0x22, 0x11, 0xff));
                all += std::to_string(g) + ":" + s.out + " ";
            }
            puts(all.c_str());
            continue;
        }
        std::string text;
        for (size_t i = 0; i + 1 < a[11].size(); i += 2) text.push_back((char)strtol(a[11].substr(i, 2).c_str(), nullptr, 16));
        int start = atoi(a[12].c_str()), end = atoi(a[13].c_str());
        hb_font_set_ptem(font, strtof(a[9].c_str(), nullptr));
        hb_buffer_t* b = hb_buffer_create();
        hb_buffer_set_cluster_level(b, (hb_buffer_cluster_level_t)atoi(a[8].c_str()));
        hb_buffer_set_flags(b, (hb_buffer_flags_t)atoi(a[7].c_str()));
        hb_buffer_add_utf8(b, text.data(), (int)text.size(), start, end - start);
        if (a[0] == "G") {
            hb_buffer_guess_segment_properties(b);
            char t[5] = {0};
            hb_tag_to_string(hb_script_to_iso15924_tag(hb_buffer_get_script(b)), t);
            printf("%d %s\n", (int)hb_buffer_get_direction(b), t);
            hb_buffer_destroy(b);
            continue;
        }
        hb_buffer_set_direction(b, (hb_direction_t)atoi(a[4].c_str()));
        hb_buffer_set_script(b, a[5].empty() ? HB_SCRIPT_COMMON : hb_script_from_iso15924_tag(tag(a[5])));
        if (!a[6].empty()) hb_buffer_set_language(b, hb_language_from_string(a[6].c_str(), -1));
        std::vector<hb_feature_t> fs;
        if (!a[10].empty())
            for (auto& f : split(a[10], ',')) {
                auto p = split(f, ':');
                fs.push_back({tag(p[0]), (uint32_t)strtoul(p[1].c_str(), nullptr, 10), (unsigned)strtoul(p[2].c_str(), nullptr, 10),
                              (unsigned)strtoul(p[3].c_str(), nullptr, 10)});
            }
        hb_shape(font, b, fs.data(), fs.size());
        unsigned n = 0;
        hb_glyph_info_t* info = hb_buffer_get_glyph_infos(b, &n);
        hb_glyph_position_t* pos = hb_buffer_get_glyph_positions(b, &n);
        for (unsigned i = 0; i < n; i++)
            printf("%u=%u+%d,%d@%d,%d#%u|", info[i].codepoint, info[i].cluster, pos[i].x_advance, pos[i].y_advance, pos[i].x_offset, pos[i].y_offset,
                   hb_glyph_info_get_glyph_flags(&info[i]));
        printf("\n");
        hb_buffer_destroy(b);
    }
}
