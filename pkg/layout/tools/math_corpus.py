"""Formulas as slides and papers have them, and the odd cases MathML has: for `gen_math_pages.py`."""


def r(*x): return "<mrow>" + "".join(x) + "</mrow>"
def i(x): return f"<mi>{x}</mi>"
def n(x): return f"<mn>{x}</mn>"
def o(x, a=""): return f"<mo{' ' + a if a else ''}>{x}</mo>"
def t(x): return f"<mtext>{x}</mtext>"
def frac(a, b, x=""): return f"<mfrac{' ' + x if x else ''}>{a}{b}</mfrac>"
def sq(*x): return "<msqrt>" + "".join(x) + "</msqrt>"
def root(a, b): return f"<mroot>{a}{b}</mroot>"
def sub(a, b): return f"<msub>{a}{b}</msub>"
def sup(a, b): return f"<msup>{a}{b}</msup>"
def ss(a, b, c): return f"<msubsup>{a}{b}{c}</msubsup>"
def un(a, b, x=""): return f"<munder{' ' + x if x else ''}>{a}{b}</munder>"
def ov(a, b, x=""): return f"<mover{' ' + x if x else ''}>{a}{b}</mover>"
def uo(a, b, c, x=""): return f"<munderover{' ' + x if x else ''}>{a}{b}{c}</munderover>"
def tab(*rows, a=""): return f"<mtable{' ' + a if a else ''}>" + "".join("<mtr>" + "".join(f"<mtd>{c}</mtd>" for c in q) + "</mtr>" for q in rows) + "</mtable>"
def par(*x, a="(", b=")"): return r(o(a), *x, o(b))
def acc(a, c): return ov(a, o(c), 'accent="true"')


x, y, z, a, b, c, k, m, e = map(i, "xyzabckme")
P, M, E = o("+"), o("−"), o("=")
two = n("2")
INF = i("∞")
SUM, INT, PROD, LIM = o("∑"), o("∫"), o("∏"), o("lim", 'movablelimits="true"')
dots = o("⋯")

F = {
    "quadratic": r(x, E, frac(r(M, b, o("±"), sq(sup(b, two), M, n("4"), a, c)), r(two, a))),
    "pythagoras": r(sup(a, two), P, sup(b, two), E, sup(c, two)),
    "euler": r(sup(e, r(i("i"), i("π"))), P, n("1"), E, n("0")),
    "einstein": r(i("E"), E, m, sup(c, two)),
    "gauss_sum": r(uo(SUM, r(k, E, n("1")), i("n")), k, E, frac(r(i("n"), par(i("n"), P, n("1"))), two)),
    "basel": r(uo(SUM, r(i("n"), E, n("1")), INF), frac(n("1"), sup(i("n"), two)), E, frac(sup(i("π"), two), n("6"))),
    "gaussian_int": r(ss(INT, r(M, INF), INF), sup(e, r(M, sup(x, two))), t("\u2009"), i("d"), x, E, sq(i("π"))),
    "derivative": r(sup(i("f"), o("′")), par(x), E, un(LIM, r(i("h"), o("→"), n("0"))), frac(r(i("f"), par(x, P, i("h")), M, i("f"), par(x)), i("h"))),
    "matrix2": par(tab((a, b), (c, i("d")))),
    "matrix_brackets": r(i("A"), E, r(o("["), tab((n("1"), n("0"), n("0")), (n("0"), n("1"), n("0")), (n("0"), n("0"), n("1"))), o("]"))),
    "determinant": r(i("det"), i("A"), E, r(o("|"), tab((a, b), (c, i("d"))), o("|")), E, a, i("d"), M, b, c),
    "cases": r(o("|"), x, o("|"), E, r(o("{"), tab((x, r(t("if "), x, o("≥"), n("0"))), (r(M, x), r(t("if "), x, o("&lt;"), n("0")))))),
    "bayes": r(i("P"), par(i("A"), o("|", 'stretchy="false"'), i("B")), E, frac(r(i("P"), par(i("B"), o("|"), i("A")), i("P"), par(i("A"))), r(i("P"), par(i("B"))))),
    "normal_pdf": r(i("f"), par(x), E, frac(n("1"), r(i("σ"), sq(two, i("π")))), sup(e, r(M, frac(n("1"), two), sup(par(frac(r(x, M, i("μ")), i("σ"))), two)))),
    "binomial": r(par(frac(i("n"), k, 'linethickness="0"')), E, frac(r(i("n"), o("!")), r(k, o("!"), par(i("n"), M, k), o("!")))),
    "binomial_theorem": r(sup(par(x, P, y), i("n")), E, uo(SUM, r(k, E, n("0")), i("n")), par(frac(i("n"), k, 'linethickness="0"')), sup(x, r(i("n"), M, k)), sup(y, k)),
    "taylor": r(i("f"), par(x), E, uo(SUM, r(i("n"), E, n("0")), INF), frac(r(sup(i("f"), par(i("n"))), par(a)), r(i("n"), o("!"))), sup(par(x, M, a), i("n"))),
    "cont_frac": r(i("φ"), E, n("1"), P, frac(n("1"), r(n("1"), P, frac(n("1"), r(n("1"), P, frac(n("1"), r(n("1"), P, o("⋱")))))))),
    "nested_roots": r(sq(n("1"), P, sq(n("1"), P, sq(n("1"), P, sq(n("1"), P, x))))),
    "cube_root": r(root(r(x, P, y), n("3")), E, sup(r(par(x, P, y)), frac(n("1"), n("3")))),
    "big_index_root": root(frac(a, b), r(i("n"), P, n("1"))),
    "maxwell": r(o("∇"), o("×"), acc(i("E"), "→"), E, M, frac(r(o("∂"), acc(i("B"), "→")), r(o("∂"), i("t")))),
    "schrodinger": r(i("i"), i("ℏ"), frac(o("∂"), r(o("∂"), i("t"))), i("Ψ"), par(i("𝐫"), o(","), i("t")), E, acc(i("H"), "^"), i("Ψ"), par(i("𝐫"), o(","), i("t"))),
    "stokes": r(ss(o("∮"), r(o("∂"), i("S")), t("")), i("𝐅"), o("⋅"), i("d"), i("𝐫"), E, sub(o("∬"), i("S")), par(o("∇"), o("×"), i("𝐅")), o("⋅"), i("d"), i("𝐒")),
    "fourier": r(acc(i("f"), "^"), par(i("ξ")), E, ss(INT, r(M, INF), INF), i("f"), par(x), sup(e, r(M, two, i("π"), i("i"), x, i("ξ"))), i("d"), x),
    "softmax": r(i("softmax"), sub(par(z), i("i")), E, frac(sup(e, sub(z, i("i"))), r(uo(SUM, r(i("j"), E, n("1")), i("K")), sup(e, sub(z, i("j")))))),
    "attention": r(i("Attention"), par(i("Q"), o(","), i("K"), o(","), i("V")), E, i("softmax"), par(frac(r(i("Q"), sup(i("K"), i("T"))), sq(sub(i("d"), k)))), i("V")),
    "cross_entropy": r(i("ℒ"), E, M, frac(n("1"), i("N")), uo(SUM, r(i("i"), E, n("1")), i("N")), sub(y, i("i")), i("log"), sub(acc(y, "^"), i("i"))),
    "gradient_step": r(sub(i("θ"), r(i("t"), P, n("1"))), E, sub(i("θ"), i("t")), M, i("η"), sub(o("∇"), i("θ")), i("J"), par(sub(i("θ"), i("t")))),
    "adam": r(sub(acc(m, "^"), i("t")), E, frac(sub(m, i("t")), r(n("1"), M, ss(i("β"), n("1"), i("t"))))),
    "norm": r(sub(r(o("‖"), x, o("‖")), two), E, sq(uo(SUM, r(i("i"), E, n("1")), i("n")), ss(x, i("i"), two))),
    "dirac": r(o("⟨"), i("ψ"), o("|"), acc(i("A"), "^"), o("|"), i("ψ"), o("⟩")),
    "floor_ceil": r(o("⌊"), frac(i("n"), two), o("⌋"), P, o("⌈"), frac(i("n"), two), o("⌉"), E, i("n")),
    "set_builder": r(i("S"), E, r(o("{"), x, o("∈"), i("ℝ"), o("|"), sup(x, two), o("&lt;"), two, o("}"))),
    "logic": r(o("∀"), i("ε"), o("&gt;"), n("0"), o("∃"), i("δ"), o("&gt;"), n("0"), o(":"), o("|"), x, M, a, o("|"), o("&lt;"), i("δ"), o("⟹"), o("|"), i("f"), par(x), M, i("L"), o("|"), o("&lt;"), i("ε")),
    "product": r(uo(PROD, r(i("i"), E, n("1")), i("n")), par(n("1"), P, sub(x, i("i")))),
    "zeta": r(i("ζ"), par(i("s")), E, un(PROD, r(i("p"), t(" prime"))), frac(n("1"), r(n("1"), M, sup(i("p"), r(M, i("s")))))),
    "sum_double": r(un(SUM, r(i("i"), o(","), i("j"))), sub(a, r(i("i"), i("j"))), sub(x, i("i")), sub(x, i("j"))),
    "integral_plain": r(ss(INT, a, b), i("f"), par(x), t("\u2009"), i("d"), x, E, i("F"), par(b), M, i("F"), par(a)),
    "integral_tall": r(ss(INT, n("0"), n("1")), frac(r(sup(x, two), P, n("1")), sq(n("1"), M, sup(x, n("4")))), i("d"), x),
    "triple_int": r(sub(o("∭"), i("V")), i("ρ"), i("d"), i("V")),
    "union": r(uo(o("⋃"), r(i("i"), E, n("1")), i("n")), sub(i("A"), i("i")), E, uo(o("⋂"), r(i("i"), E, n("1")), i("n")), ss(i("A"), i("i"), i("c"))),
    "overline": r(ov(r(x, P, y), o("¯", 'stretchy="true"')), E, acc(x, "¯"), P, acc(y, "¯")),
    "underbrace": r(un(un(r(x, P, y, P, z), o("⏟"), 'accentunder="true"'), t("three"))),
    "overbrace": r(ov(ov(r(a, P, b, P, dots, P, z), o("⏞"), 'accent="true"'), r(n("26"), t(" letters")))),
    "vector": r(ov(r(i("A"), i("B")), o("→")), E, acc(b, "→"), M, acc(a, "→")),
    "wide_hat": r(ov(r(i("A"), i("B"), i("C")), o("^", 'stretchy="true"'), 'accent="true"'), P, ov(r(x, y, z), o("~", 'stretchy="true"'), 'accent="true"')),
    "dots_accents": r(acc(x, "˙"), P, acc(x, "¨"), P, acc(y, "ˇ"), P, acc(y, "˜")),
    "arrow_label": r(i("A"), ov(o("→"), t("long label")), i("B"), un(o("⟶"), i("f")), i("C")),
    "chem": r(two, sub(i("H", ), two), P, sub(i("O"), two), o("⟶"), two, sub(i("H"), two), i("O")),
    "isotope": f"<mmultiscripts>{i('C')}{n('6')}{t('')}<mprescripts/>{n('6')}{n('14')}</mmultiscripts>",
    "tensor": r(ss(i("Γ"), r(i("μ"), i("ν")), i("λ")), E, frac(n("1"), two), sup(i("g"), r(i("λ"), i("σ"))), par(sub(o("∂"), i("μ")), sub(i("g"), r(i("σ"), i("ν"))), P, sub(o("∂"), i("ν")), sub(i("g"), r(i("σ"), i("μ"))), M, sub(o("∂"), i("σ")), sub(i("g"), r(i("μ"), i("ν"))))),
    "multi": f"<mmultiscripts>{i('R')}{i('a')}{i('b')}{i('c')}{i('d')}<mprescripts/>{i('e')}{i('f')}{i('g')}{i('h')}</mmultiscripts>",
    "sup_sup": r(sup(two, sup(two, sup(two, x))), E, sup(sup(a, b), c)),
    "sub_sub": sub(x, sub(y, sub(z, i("i")))),
    "frac_in_sup": sup(e, frac(r(M, sub(i("E"), a)), r(k, i("T")))),
    "frac_nested": frac(r(n("1"), P, frac(a, b)), r(n("1"), M, frac(c, i("d")))),
    "aligned": tab((r(sup(par(a, P, b), two)), r(E, sup(a, two), P, two, a, b, P, sup(b, two))), ("", r(E, frac(n("4"), two), a, b, P, sup(b, two)))),
    "system": r(o("{"), tab((r(two, x, P, y), r(E, n("5"))), (r(x, M, n("3"), y), r(E, M, n("1"))))),
    "block_matrix": par(tab((sub(a, n("11")), dots, sub(a, r(n("1"), i("n")))), (o("⋮"), o("⋱"), o("⋮")), (sub(a, r(m, n("1"))), dots, sub(a, r(m, i("n")))))),
    "big_parens": r(o("("), o("("), o("("), frac(frac(a, b), frac(c, i("d"))), o(")"), o(")"), o(")")),
    "abs_frac": r(o("|"), frac(a, b), o("|"), o("≤"), frac(r(o("|"), a, o("|")), r(o("|"), b, o("|")))),
    "slash": r(a, o("/"), b, E, frac(a, b), o("/"), n("1")),
    "text_mix": r(t("speed"), E, frac(t("distance"), t("time"))),
    "functions": r(sup(i("sin"), two), i("θ"), P, sup(i("cos"), two), i("θ"), E, n("1")),
    "log_base": r(sub(i("log"), two), n("1024"), E, n("10")),
    "argmax": r(un(o("arg max", 'movablelimits="false"'), i("θ")), i("p"), par(i("D"), o("|"), i("θ"))),
    "percent": r(n("3.14"), o("%"), P, n("1,000"), t("\u00a0km")),
    "color": r(f'<mstyle mathcolor="#c2410c">{x}{P}{y}</mstyle>', E, f'<mstyle mathbackground="#fde68a">{z}</mstyle>'),
    "phantom": r(x, f"<mphantom>{P}{y}</mphantom>", E, z),
    "padded": r(x, f'<mpadded width="2em" height="1.5em" depth="0.5em" lspace="0.5em" voffset="0.3em" mathbackground="#ddd">{y}</mpadded>', z),
    "space": r(x, '<mspace width="1em"/>', y, '<mspace width="2em" height="1em" depth="0.5em" mathbackground="#ccc"/>', z),
    "error": f"<merror>{x}{P}</merror>",
    "semantics": f"<semantics>{r(sup(x, two), P, n('1'))}<annotation encoding='application/x-tex'>x^2+1</annotation></semantics>",
    "display_in": r(f'<mstyle displaystyle="true">{uo(SUM, r(i("i"), E, n("0")), i("n"))}{frac(a, b)}</mstyle>', P, f'<mstyle displaystyle="false">{uo(SUM, r(i("i"), E, n("0")), i("n"))}{frac(a, b)}</mstyle>'),
    "scriptlevel": r(x, f'<mstyle scriptlevel="1">{x}</mstyle>', f'<mstyle scriptlevel="2">{x}</mstyle>', f'<mstyle scriptlevel="+1">{x}</mstyle>', f'<mstyle mathsize="150%">{x}</mstyle>'),
    "thick_frac": r(frac(a, b, 'linethickness="3px"'), P, frac(a, b, 'linethickness="200%"')),
    "op_space": r(a, o("=", 'lspace="1em" rspace="0"'), b, o("+", 'lspace="0" rspace="0"'), c, o(","), M, x, o("("), M, y, o(")")),
    "op_sizes": r(o("(", 'minsize="3em"'), x, o(")", 'maxsize="1em"'), o("[", 'symmetric="false"'), frac(a, frac(b, c)), o("]")),
    "variants": r(i("ab"), i("x"), '<mi mathvariant="normal">x</mi>', i("α"), i("Γ"), i("ı"), i("h")),
    "row_spaces": "<mrow> <mi> x </mi> <mo> + </mo> <mn> 1 </mn> <mtext> a  b </mtext> </mrow>",
}

# Four rules more than formulas: places with a style of their own.
PLAIN = {
    "empty": "", "empty_row": "<mrow></mrow>", "bad_frac": "<mfrac><mi>a</mi></mfrac>", "bad_sup": "<msup><mi>a</mi><mi>b</mi><mi>c</mi></msup>",
    "raw_text": "x+1", "unknown": "<mfoo><mi>x</mi><mo>+</mo></mfoo>", "ms": "<ms>abc</ms>", "html_in": "<mtext>see <b>this</b> one</mtext>",
    "action": "<maction><mi>x</mi><mi>y</mi></maction>", "table_spans": tab((a, b, c)).replace("<mtd>", '<mtd columnspan="2">', 1),
    "abs": r(x, '<mi style="position:absolute">q</mi>', y), "margins": r(x, '<mi style="margin:3px 5px 7px 11px;border:2px solid;padding:1px 4px">q</mi>', y),
    "frac_padded": '<mfrac style="padding:5px 7px;border:1px solid"><mi>a</mi><mi>b</mi></mfrac>', "sqrt_padded": f'<msqrt style="padding:5px 7px;border:1px solid">{x}{P}{y}</msqrt>',
    "sized": '<mrow style="width:100px;height:40px;background:#eee"><mi>x</mi></mrow>', "rtl": f'<mrow dir="rtl">{x}{P}{y}{E}{sup(z, two)}</mrow>',
    "mo_in_sup": r(sup(o("∑"), two), x), "embellished": r(a, sub(o("="), i("x")), b, ov(o("="), i("!")), c), "lone_mo": o("∑"), "only_paren": o("("),
}


def sp(w, u, d): return f'<mspace width="{w}px" height="{u}px" depth="{d}px"/>'
SM = '<mtext style="font-size:10px">x</mtext>'; PO = o("("); LP = o("(", 'symmetric="false"'); TX = sp(5, 30, 30); BR = o("⏞"); WX = sp(120, 5, 5)
_n = [r(PO), r(PO, TX), r(r(PO, TX)), r(r(r(PO, TX))), r(r(PO, TX), SM), r(r(PO), sp(5, 45, 45)), r(r(PO, TX), sp(5, 45, 45)), r(r(PO, TX), PO), r(r(PO, TX), r(PO)), r(sup(r(PO, TX), SM), SM),
  frac(r(PO, TX), SM), ov(r(PO, TX), SM), r(r(PO, TX), r(PO, sp(5, 45, 45))), r(r(PO, TX), PO, SM), r(PO, r(PO, TX), SM), r(r(PO, TX), r(PO, SM)), r(r(LP, sp(5, 40, 5)), r(LP, sp(5, 5, 40))),
  r(r(LP, sp(5, 40, 5)), sp(5, 5, 40)), r(LP, sp(5, 40, 5)), r(r(r(PO, TX), SM), SM, PO), ov(WX, BR), ov(BR, WX), ov(BR, BR), ov(WX, ov(BR, SM)), ov(ov(BR, WX), sp(200, 5, 5)), ov(ov(BR, WX), SM), uo(WX, BR, BR), uo(BR, BR, WX)]
for _f in (lambda c: frac(c, SM), lambda c: sup(c, SM), lambda c: ss(c, SM, SM), lambda c: f"<mmultiscripts>{c}{SM}{SM}</mmultiscripts>", lambda c: ov(c, SM), lambda c: f"<mpadded>{c}</mpadded>", lambda c: f"<mstyle>{c}</mstyle>", lambda c: f"<semantics>{c}</semantics>", lambda c: sq(c)):
    _n += [r(_f(PO), TX), ov(WX, _f(BR))]
# The form of an operator goes by its neighbours, whatever they are.
_m, _g, _b, _hid = o("−"), sp(8, 60, 20), o("|"), '<mi style="display:none">y</mi>'
_n += [r(r(_m), two), r(sup(_m, two), two), r(two, sup(_m, two), two), r(two, r(_m, sp(0, 1, 0)), two), r(two, r(sp(0, 1, 0), _m), two), r(two, r(sp(0, 1, 0), _m, sp(0, 1, 0)), two), r(two, f"<semantics>{_m}<annotation>x</annotation></semantics>", two), r(two, r(_m, _hid), two),
  r(_b, _g), r(_g, _b), r(_g, _b, _g), r(r(_b), _g), r(ov(_b, two), _g), r(_hid, _b, _g), f"<mrow> <!-- x --> {_b}{_g} </mrow>", r(o("(", 'minsize="7em"'), x, o("‖", 'minsize="7em"')), r(sq(sp(9, 90, 90)))]
NEST = {f"n{i}": v for i, v in enumerate(_n)}
